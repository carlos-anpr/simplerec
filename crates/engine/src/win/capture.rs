//! Screen and window capture: Windows Graphics Capture, and Desktop Duplication for screens and
//! for a window that fills its screen while Windows Graphics Capture sends nothing.

use std::error::Error;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows::System::DispatcherQueueController;
use windows::Win32::Foundation::{CloseHandle, E_INVALIDARG, HANDLE, HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Direct3D11::{D3D11_TEXTURE2D_DESC, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11Texture2D};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, DXGI_ERROR_UNSUPPORTED, IDXGIFactory1};
use windows::Win32::Graphics::Gdi::{
    DISPLAY_DEVICEW, EnumDisplayDevicesW, GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTONULL, MONITORINFO,
    MONITORINFOEXW, MonitorFromWindow,
};
use windows::Win32::System::Power::{PowerCreateRequest, PowerRequestDisplayRequired, PowerRequestSystemRequired, PowerSetRequest};
use windows::Win32::System::Threading::{
    GetCurrentThreadId, OpenProcess, POWER_REQUEST_CONTEXT_SIMPLE_STRING, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW, REASON_CONTEXT, REASON_CONTEXT_0,
};
use windows::Win32::System::WinRT::{CreateDispatcherQueueController, DQTAT_COM_NONE, DQTYPE_THREAD_CURRENT, DispatcherQueueOptions};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, EDD_GET_DEVICE_INTERFACE_NAME, GW_HWNDPREV, GW_OWNER, GWL_EXSTYLE, GetMessageW, GetWindow, GetWindowLongPtrW,
    GetWindowRect, GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, KillTimer, MSG, PM_REMOVE, PeekMessageW, PostQuitMessage,
    PostThreadMessageW, SetTimer, TranslateMessage, WM_QUIT, WM_TIMER, WS_EX_LAYERED, WS_EX_TRANSPARENT,
};
use windows::core::{Interface, PCWSTR, PWSTR};
use windows_capture::capture::{CaptureControl, Context, GraphicsCaptureApiHandler};
use windows_capture::d3d11::create_d3d_device;
use windows_capture::frame::Frame;
use windows_capture::graphics_capture_api::{GraphicsCaptureApi, InternalCaptureControl};
use windows_capture::monitor::Monitor;
use windows_capture::settings::{
    ColorFormat, CursorCaptureSettings, DirtyRegionSettings, DrawBorderSettings, MinimumUpdateIntervalSettings, SecondaryWindowSettings,
    Settings,
};
use windows_capture::window::Window;
use windows_future::AsyncActionCompletedHandler;

use super::duplication::{Duplication, OnFrame, Picture, Screen, device_for, hdr_white};
use super::encoder::{Com, Encoder, EncoderSettings, Outputs};
use crate::capture::{RecordConfig, SessionOptions, Source, SourceId};
use crate::media::Clock;

type BoxError = Box<dyn Error + Send + Sync>;
type Size = (u32, u32);

/// Lists capturable monitors and top-level windows (excluding our own).
pub fn list_sources() -> Vec<Source> {
    let mut out = list_displays();
    let own_pid = std::process::id();
    for w in Window::enumerate().unwrap_or_default() {
        let Ok(title) = w.title() else { continue };
        if title.trim().is_empty() || window_owner(w.as_raw_hwnd() as isize) == Some(own_pid) || cloaked(&w) {
            continue;
        }
        // app.rs finds a saved window again by the executable after the last " — ".
        let process = window_owner(w.as_raw_hwnd() as isize).and_then(process_exe).unwrap_or_default();
        out.push(Source {
            id: SourceId::Window(w.as_raw_hwnd() as isize),
            label: format!("{title} — {process}"),
        });
    }
    out
}

/// Lists capturable monitors.
pub fn list_displays() -> Vec<Source> {
    let mut out = Vec::new();
    for (i, m) in Monitor::enumerate().unwrap_or_default().into_iter().enumerate() {
        let (w, h) = (m.width().unwrap_or(0), m.height().unwrap_or(0));
        let name = m.device_string().unwrap_or_default();
        out.push(Source {
            id: SourceId::Monitor(m.as_raw_hmonitor() as isize),
            label: format!("Pantalla {} ({}×{}) {}", i + 1, w, h, name).trim_end().to_string(),
        });
    }
    // The main screen first: it is the one picked when no source was saved. Its number stays,
    // so that a saved choice still finds its screen.
    let primary = Monitor::primary().ok().map(|m| SourceId::Monitor(m.as_raw_hmonitor() as isize));
    if let Some(i) = out.iter().position(|s| Some(s.id) == primary) {
        out[..=i].rotate_right(1);
    }
    out
}

/// What tells the monitor from any other while it is connected and when it is back, when Windows
/// gives it another handle and maybe another number: two of the same model have the same name.
pub fn display_id(monitor: isize) -> Option<String> {
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    let mut device = DISPLAY_DEVICEW {
        cb: size_of::<DISPLAY_DEVICEW>() as u32,
        ..Default::default()
    };
    unsafe {
        GetMonitorInfoW(HMONITOR(monitor as *mut _), &mut info.monitorInfo).ok().ok()?;
        EnumDisplayDevicesW(PCWSTR(info.szDevice.as_ptr()), 0, &mut device, EDD_GET_DEVICE_INTERFACE_NAME)
            .ok()
            .ok()?;
    }
    let id = device.DeviceID;
    let len = id.iter().position(|&c| c == 0).unwrap_or(id.len());
    (len > 0).then(|| String::from_utf16_lossy(&id[..len]))
}

/// Whether the monitor is still connected.
pub fn display_connected(monitor: isize) -> bool {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    unsafe { GetMonitorInfoW(HMONITOR(monitor as *mut _), &mut info) }.as_bool()
}

/// Whether the window is still open.
pub fn window_open(hwnd: isize) -> bool {
    unsafe { IsWindow(Some(HWND(hwnd as *mut _))) }.as_bool()
}

pub fn window_owner(hwnd: isize) -> Option<u32> {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(HWND(hwnd as *mut _), Some(&mut pid)) };
    (pid != 0).then_some(pid)
}

/// The executable's file name of process `pid`, as `game.exe`. Asks only for what any process may
/// be asked: reading its modules is refused for a game behind an anti-cheat and for one run as
/// administrator, which left them out of the audio list.
fn process_exe(pid: u32) -> Option<String> {
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let mut path = [0u16; 1024];
    let mut len = path.len() as u32;
    let read = unsafe { QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, windows::core::PWSTR(path.as_mut_ptr()), &mut len) };
    let _ = unsafe { CloseHandle(process) };
    read.ok()?;
    let path = std::path::PathBuf::from(String::from_utf16_lossy(&path[..len as usize]));
    Some(path.file_name()?.to_string_lossy().into_owned())
}

/// A window the desktop hides while it is still "visible": a suspended Store app, one on another
/// virtual desktop. Capturing it gives no picture.
fn cloaked(window: &Window) -> bool {
    let mut cloaked = 0u32;
    let hwnd = HWND(window.as_raw_hwnd());
    let read = unsafe { DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, (&raw mut cloaked).cast(), size_of::<u32>() as u32) };
    read.is_ok() && cloaked != 0
}

/// State shared between the capture thread, the audio mixer and the UI.
pub struct Shared {
    device: Mutex<Option<Com<ID3D11Device>>>,
    pub frames: AtomicU64,
    /// Drives video and audio timestamps. A pause leaves it running: only the file leaves it out.
    pub clock: Arc<Clock>,
    /// Set once the encoder is pulling samples and the clock has started.
    pub encoder_ready: Arc<AtomicBool>,
    pub encoder: Mutex<Option<Encoder>>,
    /// El archivo se puede solicitar antes de iniciar el codificador.
    pub outputs: Arc<Mutex<Outputs>>,
    /// Capture size and encoded size, known once the encoder exists.
    pub sizes: Mutex<Option<(Size, Size)>>,
    /// The size the recording was set up for, known once the encoder exists.
    on_end: Option<crate::Waker>,
}

impl Shared {
    fn new(on_end: Option<crate::Waker>) -> Self {
        Self {
            device: Mutex::new(None),
            frames: AtomicU64::new(0),
            clock: Arc::new(Clock::new()),
            encoder_ready: Arc::new(AtomicBool::new(false)),
            encoder: Mutex::new(None),
            outputs: Arc::default(),
            sizes: Mutex::new(None),

            on_end,
        }
    }

    #[cfg(test)]
    pub(crate) fn new_for_test() -> Self {
        Self::new(None)
    }
}

struct Flags {
    shared: Arc<Shared>,
    record: Option<RecordConfig>,
    fps: u32,
}

/// What is done with each captured picture, whichever way it was captured.
struct Sink {
    flags: Flags,
    /// Top-left corner of the recorded region, if there is one; fixed when the encoder is created.
    region: Option<(u32, u32)>,
}

/// Windows Graphics Capture's side of a capture.
struct Handler {
    sink: Sink,
    /// Of the screen captured, or the window's, as [`hdr_white`] gives it.
    hdr_white: Option<f32>,
    /// The pictures of a screen in HDR, made 8-bit.
    picture: Picture,
}

impl Handler {
    fn of(sink: Sink, hdr_white: Option<f32>) -> Self {
        Self {
            sink,
            hdr_white,
            picture: Picture::default(),
        }
    }
}

/// What Windows Graphics Capture is asked for: a screen in HDR as it is, see `duplication::duplicate`.
fn color_format(hdr_white: Option<f32>) -> ColorFormat {
    if hdr_white.is_some() {
        ColorFormat::Rgba16F
    } else {
        ColorFormat::Bgra8
    }
}

impl GraphicsCaptureApiHandler for Handler {
    type Flags = (Flags, Option<f32>);
    type Error = BoxError;

    fn new(ctx: Context<Self::Flags>) -> Result<Self, Self::Error> {
        let (flags, hdr_white) = ctx.flags;
        Ok(Self::of(Sink::new(flags), hdr_white))
    }

    fn on_frame_arrived(&mut self, frame: &mut Frame, _control: InternalCaptureControl) -> Result<(), Self::Error> {
        let (device, context, texture) = (frame.device(), frame.device_context(), frame.as_raw_texture());
        if self.hdr_white.is_none() {
            return self.sink.frame(device, context, texture, false);
        }
        let lock: ID3D11Multithread = context.cast()?;
        unsafe { lock.Enter() };
        let taken = self.picture.take(device, context, texture, self.hdr_white);
        unsafe { lock.Leave() };
        match taken? {
            Some(picture) => self.sink.frame(device, context, picture, true),
            None => Ok(()),
        }
    }

    fn on_closed(&mut self) -> Result<(), Self::Error> {
        self.sink.ended();
        Ok(())
    }
}

/// Window Capture, on a thread and a graphics device of its own: Windows Graphics Capture of the
/// window, and of the screen the window fills while it fills it. Windows Graphics Capture shows a
/// game in exclusive full screen (an OpenGL game such as Minecraft Java) as one frozen picture,
/// and while it runs, a duplication of that screen keeps being taken away; so it is stopped
/// meanwhile. Both use the same device, so a recording goes on through the same encoder.
struct WindowCapture {
    stop: Arc<AtomicBool>,
    /// The thread's id, to wake its message loop.
    thread_id: u32,
    thread: Option<JoinHandle<Result<(), String>>>,
}

/// What a window capture needs besides the window.
struct WindowOptions {
    fps: u32,
    cursor: bool,
}

impl WindowCapture {
    fn start(window: isize, options: WindowOptions, flags: Flags) -> Result<Self, String> {
        let stop = Arc::new(AtomicBool::new(false));
        let (started, is_started) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("window-capture".into())
            .spawn({
                let stop = stop.clone();
                move || capture_window(HWND(window as *mut _), &options, Sink::new(flags), &stop, started)
            })
            .map_err(|e| e.to_string())?;
        match is_started.recv() {
            Ok(thread_id) => Ok(Self {
                stop,
                thread_id,
                thread: Some(thread),
            }),
            Err(_) => match thread.join() {
                Ok(Err(e)) => Err(e),
                // The window closed first: the capture has ended, as when it closes later.
                Ok(Ok(())) => Ok(Self {
                    stop,
                    thread_id: 0,
                    thread: None,
                }),
                Err(_) => Err("window capture crashed".into()),
            },
        }
    }

    fn is_finished(&self) -> bool {
        self.thread.as_ref().is_none_or(JoinHandle::is_finished)
    }

    /// Stops the thread and returns the error it ended with, if any.
    fn stop(mut self) -> Result<(), String> {
        self.end()
    }

    fn end(&mut self) -> Result<(), String> {
        self.stop.store(true, Ordering::Release);
        let Some(thread) = self.thread.take() else { return Ok(()) };
        // Only while the thread is there: once it ends, its id can be given to another thread.
        let _ = unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM::default(), LPARAM::default()) };
        thread.join().unwrap_or_else(|_| Err("window capture crashed".into()))
    }
}

impl Drop for WindowCapture {
    fn drop(&mut self) {
        let _ = self.end();
    }
}

/// A screen that could not be duplicated on the window capture's device, and until when it is
/// not tried again (never, if this graphics card cannot duplicate it).
type NoDuplication = Option<(isize, Option<Instant>)>;

/// The window capture's thread. Sends its id on `started` once capturing.
fn capture_window(window: HWND, options: &WindowOptions, sink: Sink, stop: &AtomicBool, started: mpsc::Sender<u32>) -> Result<(), String> {
    super::sys::init_com();
    // Windows Graphics Capture hands its pictures over through this thread's dispatcher queue.
    let queue = DispatcherQueueOptions {
        dwSize: size_of::<DispatcherQueueOptions>() as u32,
        threadType: DQTYPE_THREAD_CURRENT,
        apartmentType: DQTAT_COM_NONE,
    };
    let controller = unsafe { CreateDispatcherQueueController(queue) }.map_err(|e| e.to_string())?;
    // On the graphics card of the window's screen, which can duplicate it (a laptop with two).
    let (device, context) = match device_for(monitor_of(window)) {
        Ok(d) => d,
        Err(_) => create_d3d_device().map_err(|e| e.to_string())?,
    };
    // The encoder, the screenshot and the window use the device from other threads.
    let _ = unsafe {
        context
            .cast::<ID3D11Multithread>()
            .map_err(|e| e.to_string())?
            .SetMultithreadProtected(true)
    };
    let thread_id = unsafe { GetCurrentThreadId() };
    let handler = Arc::new(parking_lot::Mutex::new(Handler::of(sink, None)));
    // A picture that could not be recorded ends the capture; a duplication that fails does not.
    let unusable = Arc::new(Mutex::new(None));
    let mut on_frame: OnFrame = Box::new({
        let (handler, unusable) = (handler.clone(), unusable.clone());
        move |device: &_, context: &_, texture: &_| {
            let used = handler.lock().sink.frame(device, context, texture, true);
            if let Err(e) = &used {
                *unusable.lock().unwrap() = Some(e.to_string());
            }
            used
        }
    });
    // Looks four times a second whether the window fills its screen.
    let timer = unsafe { SetTimer(None, 0, 250, None) };
    let mut started = Some(started);
    let mut no_duplication: NoDuplication = None;
    let result = loop {
        if stop.load(Ordering::Acquire) {
            break Ok(());
        }
        if let Some(monitor) = fills_screen(window).filter(|&m| may_duplicate(no_duplication, m)) {
            match Screen::open_on(monitor, &device) {
                Ok(screen) => {
                    if let Some(s) = started.take() {
                        let _ = s.send(thread_id);
                    }
                    // Until the window no longer fills it (Alt+Tab, a window again) or it closes.
                    let ran = screen.run(
                        options.fps,
                        options.cursor,
                        stop,
                        &mut || fills_screen(window) == Some(monitor),
                        &mut on_frame,
                    );
                    if let Some(e) = unusable.lock().unwrap().take() {
                        break Err(e);
                    }
                    // The screen could not be duplicated after all: the window's capture goes on.
                    if ran.is_err() {
                        no_duplication = Some((monitor, None));
                    }
                    continue;
                }
                // Another graphics card's screen: not again. Anything else (the screen changing
                // mode, a rotated screen) is tried again later.
                Err(e) => {
                    let wait = if e.code() == DXGI_ERROR_UNSUPPORTED { 10 } else { 2 };
                    let again = (e.code() != E_INVALIDARG).then(|| Instant::now() + Duration::from_secs(wait));
                    no_duplication = Some((monitor, again));
                }
            }
        }
        if !window_open(window.0 as isize) {
            handler.lock().sink.ended();
            break Ok(());
        }
        let failed = Arc::new(parking_lot::Mutex::new(None));
        let monitor = monitor_of(window);
        let interval = update_interval(options.fps, monitor);
        let hdr_white = hdr_white(monitor);
        handler.lock().hdr_white = hdr_white;
        let capture = match capture_with_extras(window, options, interval, &device, &context, &handler, &failed) {
            Ok(c) => c,
            // Closing: it ends as when it closes during the capture.
            Err(_) if !window_open(window.0 as isize) || unsafe { !IsWindowVisible(window).as_bool() } => {
                handler.lock().sink.ended();
                break Ok(());
            }
            Err(e) => break Err(e),
        };
        if let Some(s) = started.take() {
            let _ = s.send(thread_id);
        }
        // Out of date once a screen changes, HDR turned on or off included.
        let screens: Option<IDXGIFactory1> = unsafe { CreateDXGIFactory1() }.ok();
        // The graphics driver restarted: Windows sends no more frames, and says nothing.
        let lost = || unsafe { device.GetDeviceRemovedReason() }.err();
        let again = || {
            fills_screen(window).is_some_and(|m| may_duplicate(no_duplication, m))
                // Moved to a screen with another refresh rate: started again with its interval.
                || (monitor_of(window) != monitor && update_interval(options.fps, monitor_of(window)) != interval)
                // The same with a screen in HDR, or the same screen now in it, or no longer.
                || ((monitor_of(window) != monitor || screens.as_ref().is_some_and(|s| unsafe { !s.IsCurrent().as_bool() }))
                    && self::hdr_white(monitor_of(window)) != hdr_white)
        };
        let fills = pump(again, || lost().is_some());
        // Set when Windows stopped the capture (the window closed) or a picture could not be used.
        let ended = capture.halt_handle().load(Ordering::Relaxed);
        capture.stop_capture();
        if let Some(e) = failed.lock().take() {
            break Err(e.to_string());
        }
        if let Some(e) = lost() {
            handler.lock().sink.ended();
            break Err(e.to_string());
        }
        // Stopped by Windows while the window is still open and fills its screen: duplicated.
        if ended && !fills && fills_screen(window).is_none_or(|m| !may_duplicate(no_duplication, m)) {
            break Ok(());
        }
    };
    unsafe {
        let _ = KillTimer(None, timer);
    }
    shut_down(&controller);
    result
}

/// The monitor a window is on, or the nearest.
fn monitor_of(window: HWND) -> isize {
    unsafe { MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST) }.0 as isize
}

/// Whether a duplication of `monitor` may be tried.
fn may_duplicate(no_duplication: NoDuplication, monitor: isize) -> bool {
    match no_duplication {
        Some((m, until)) if m == monitor => until.is_some_and(|t| Instant::now() >= t),
        _ => true,
    }
}

/// Starts Windows Graphics Capture of `window` on `device`, with the extras this Windows has.
fn capture_with_extras(
    window: HWND,
    options: &WindowOptions,
    interval: MinimumUpdateIntervalSettings,
    device: &ID3D11Device,
    context: &ID3D11DeviceContext,
    handler: &Arc<parking_lot::Mutex<Handler>>,
    failed: &Arc<parking_lot::Mutex<Option<BoxError>>>,
) -> Result<GraphicsCaptureApi, String> {
    let hdr_white = handler.lock().hdr_white;
    with_extras(options.cursor, interval, |cursor, border, interval| {
        let item = Window::from_raw_hwnd(window.0)
            .try_into()
            .map_err(|e: windows::core::Error| e.to_string())?;
        let mut capture = GraphicsCaptureApi::new(
            device.clone(),
            context.clone(),
            item,
            handler.clone(),
            cursor,
            border,
            SecondaryWindowSettings::Default,
            interval,
            DirtyRegionSettings::Default,
            color_format(hdr_white),
            unsafe { GetCurrentThreadId() },
            failed.clone(),
        )
        .map_err(|e| e.to_string())?;
        capture.start_capture().map_err(|e| e.to_string())?;
        Ok(capture)
    })
}

/// Starts a Windows Graphics Capture with `start`: without the yellow border (Windows 11) and
/// asking for no more frames than `interval` (Windows 11 24H2), and if it fails, again without what
/// this Windows may lack. Asking first whether it has them is not enough: a Windows 10 can say yes
/// and then refuse the call ("no such interface", 0x80004002), and no window could be captured.
/// The pointer comes last: a recording should only show it against the settings if there is
/// no other way. The error is that of the plainest capture.
fn with_extras<T>(
    cursor: bool,
    interval: MinimumUpdateIntervalSettings,
    mut start: impl FnMut(CursorCaptureSettings, DrawBorderSettings, MinimumUpdateIntervalSettings) -> Result<T, String>,
) -> Result<T, String> {
    use {DrawBorderSettings as Border, MinimumUpdateIntervalSettings as Interval};
    let cursor = if cursor {
        CursorCaptureSettings::WithCursor
    } else {
        CursorCaptureSettings::WithoutCursor
    };
    let mut tries = vec![(cursor, Border::WithoutBorder, interval), (cursor, Border::Default, interval)];
    if interval != Interval::Default {
        tries.extend([
            (cursor, Border::WithoutBorder, Interval::Default),
            (cursor, Border::Default, Interval::Default),
        ]);
    }
    tries.push((CursorCaptureSettings::Default, Border::Default, Interval::Default));
    let mut result = Err(String::new());
    for (cursor, border, interval) in tries {
        result = start(cursor, border, interval);
        if result.is_ok() {
            break;
        }
    }
    result
}

/// Handles the thread's messages until it is told to quit (false: the window closed, a picture
/// could not be used, or the capture is stopped) or, looking on the timer, `lost` says yes (false)
/// or `fills` does twice in a row (true): not while a window grows from the taskbar to full screen,
/// or is being moved.
fn pump(fills: impl Fn() -> bool, lost: impl Fn() -> bool) -> bool {
    let mut message = MSG::default();
    let mut looks = 0;
    loop {
        match unsafe { GetMessageW(&mut message, None, 0, 0) }.0 {
            -1 | 0 => return false,
            _ if message.message == WM_TIMER && message.hwnd.is_invalid() => {
                if lost() {
                    return false;
                }
                looks = if fills() { looks + 1 } else { 0 };
                if looks == 2 {
                    return true;
                }
            }
            _ => unsafe {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            },
        }
    }
}

/// Ends the dispatcher queue: it runs what it still has, on this thread, then quits.
fn shut_down(controller: &DispatcherQueueController) {
    let mut message = MSG::default();
    // A quit already asked for would end the wait below at once.
    while unsafe { PeekMessageW(&mut message, None, WM_QUIT, WM_QUIT, PM_REMOVE) }.as_bool() {}
    let Ok(done) = controller.ShutdownQueueAsync() else { return };
    let quit = AsyncActionCompletedHandler::new(|_, _| {
        unsafe { PostQuitMessage(0) };
        Ok(())
    });
    if done.SetCompleted(&quit).is_ok() {
        while unsafe { GetMessageW(&mut message, None, 0, 0) }.0 > 0 {
            unsafe {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
    }
}

/// The screen `window` fills, if it covers exactly all of it and nothing else shows there, as a
/// game in full screen: a picture of that screen is then a picture of the window. A maximized
/// window reaches past the screen's edges, so it is not one.
fn fills_screen(window: HWND) -> Option<isize> {
    unsafe {
        if !shown(window) {
            return None;
        }
        let monitor = MonitorFromWindow(window, MONITOR_DEFAULTTONULL);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if monitor.is_invalid() || !GetMonitorInfoW(monitor, &mut info).as_bool() {
            return None;
        }
        let mut rect = RECT::default();
        GetWindowRect(window, &mut rect).ok()?;
        if rect != info.rcMonitor {
            return None;
        }
        // Every window above it that shows on that screen would be in the picture, except the
        // window's own (its dialogs) and click-through overlays drawn over games (Steam's,
        // Discord's, the graphics card's), which show on the screen too.
        let mut above = GetWindow(window, GW_HWNDPREV);
        while let Ok(other) = above {
            if shown(other) && !owned_by(other, window) && !click_through(other) {
                let mut r = RECT::default();
                if GetWindowRect(other, &mut r).is_ok()
                    && r.left < rect.right
                    && r.right > rect.left
                    && r.top < rect.bottom
                    && r.bottom > rect.top
                {
                    return None;
                }
            }
            above = GetWindow(other, GW_HWNDPREV);
        }
        Some(monitor.0 as isize)
    }
}

/// Whether a window is drawn on the desktop: visible, not minimized, not hidden by the desktop.
fn shown(window: HWND) -> bool {
    unsafe { IsWindowVisible(window).as_bool() && !IsIconic(window).as_bool() && !cloaked(&Window::from_raw_hwnd(window.0)) }
}

/// Whether `other` belongs to `window` (its owner, or its owner's owner...).
fn owned_by(other: HWND, window: HWND) -> bool {
    let mut owner = unsafe { GetWindow(other, GW_OWNER) };
    for _ in 0..8 {
        match owner {
            Ok(o) if o == window => return true,
            Ok(o) => owner = unsafe { GetWindow(o, GW_OWNER) },
            Err(_) => return false,
        }
    }
    false
}

pub(crate) fn frame_bounds(window: HWND) -> Option<RECT> {
    let mut rect = RECT::default();
    unsafe {
        DwmGetWindowAttribute(
            window,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&raw mut rect).cast(),
            size_of::<RECT>() as u32,
        )
    }
    .ok()?;
    Some(rect)
}

/// A window that clicks go through, as overlays drawn over games are.
fn click_through(window: HWND) -> bool {
    let style = unsafe { GetWindowLongPtrW(window, GWL_EXSTYLE) } as u32;
    style & WS_EX_TRANSPARENT.0 != 0 && style & WS_EX_LAYERED.0 != 0
}

impl Sink {
    fn new(flags: Flags) -> Self {
        Self { flags, region: None }
    }

    fn frame(
        &mut self,
        device: &ID3D11Device,
        _context: &ID3D11DeviceContext,
        texture: &ID3D11Texture2D,
        _lasting: bool,
    ) -> Result<(), BoxError> {
        let shared = self.flags.shared.clone();
        if shared.frames.fetch_add(1, Ordering::Relaxed) == 0 {
            *shared.device.lock().unwrap() = Some(Com(device.clone()));
        }
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { texture.GetDesc(&mut desc) };
        let full = (desc.Width, desc.Height);

        if let Some(rec) = &self.flags.record {
            // Made outside the lock: the window, the mixer and the status reader take it every frame,
            // and starting the hardware encoder can take a moment.
            if shared.encoder.lock().unwrap().is_none() {
                let input = match crate::capture::recorded_area(rec.region, full)? {
                    Some(r) => {
                        self.region = Some((r.x, r.y));
                        (r.width, r.height)
                    }
                    None => (full.0 & !1, full.1 & !1),
                };
                let output = rec.resolution.apply(input);
                let fps = crate::config::fitting_fps(self.flags.fps, output);
                let created = Encoder::new(
                    device,
                    EncoderSettings {
                        input,
                        output,
                        fps,
                        bitrate: rec.quality.bitrate(output.0, output.1, fps),
                        audio_tracks: rec.audio_tracks,
                        hardware: rec.hardware,
                        codec: rec.codec,
                    },
                    shared.clock.clone(),
                    shared.encoder_ready.clone(),
                    shared.outputs.clone(),
                )?;
                *shared.encoder.lock().unwrap() = Some(created);
                *shared.sizes.lock().unwrap() = Some((input, output));
            }
            if let Some(enc) = shared.encoder.lock().unwrap().as_ref() {
                enc.push_frame(texture, full, self.region);
            }
        }

        Ok(())
    }

    /// The capture ended: the window notices on its next look.
    fn ended(&self) {
        if let Some(ctx) = &self.flags.shared.on_end {
            ctx();
        }
    }
}

/// The thread a session captures on.
enum Control {
    /// Windows Graphics Capture: windows, and screens that cannot be duplicated.
    Wgc(CaptureControl<Handler, BoxError>),
    /// Desktop Duplication: screens, also with a game in exclusive full screen.
    Duplication(Duplication),
    /// Window Capture.
    Window(WindowCapture),
}

impl Control {
    fn is_finished(&self) -> bool {
        match self {
            Self::Wgc(c) => c.is_finished(),
            Self::Duplication(d) => d.is_finished(),
            Self::Window(w) => w.is_finished(),
        }
    }

    /// Stops the thread (if it still runs) and returns the error it ended with, if any.
    fn stop(self) -> Result<(), String> {
        match self {
            Self::Wgc(c) if c.is_finished() => c.wait().map_err(|e| e.to_string()),
            Self::Wgc(c) => c.stop().map_err(|e| e.to_string()),
            Self::Duplication(d) => d.stop(),
            Self::Window(w) => w.stop(),
        }
    }
}

pub struct Session {
    control: Option<Control>,
    pub shared: Arc<Shared>,
    /// Mientras se graba.
    _awake: Option<Awake>,
}

impl Session {
    pub fn start(opts: SessionOptions, on_end: Option<crate::Waker>) -> Result<Self, String> {
        let shared = Arc::new(Shared::new(on_end));
        let awake = opts.record.is_some().then(Awake::new).flatten();
        // A screen is duplicated: Windows Graphics Capture shows a game in
        // exclusive full screen as one frozen picture. It is used where duplication cannot start.
        if let SourceId::Monitor(monitor) = opts.source {
            let mut sink = Sink::new(flags(&opts, &shared));
            let on_frame = Box::new(move |device: &_, context: &_, texture: &_| sink.frame(device, context, texture, true));
            let on_end = shared.on_end.clone();
            let on_end = Box::new(move || {
                if let Some(ctx) = on_end {
                    ctx();
                }
            });
            if let Ok(d) = Duplication::start(monitor, opts.fps, opts.cursor, on_frame, on_end) {
                return Ok(Self {
                    control: Some(Control::Duplication(d)),
                    shared,
                    _awake: awake,
                });
            }
        }
        if let SourceId::Window(window) = opts.source {
            let options = WindowOptions {
                fps: opts.fps,
                cursor: opts.cursor,
            };
            let capture = WindowCapture::start(window, options, flags(&opts, &shared))?;
            return Ok(Self {
                control: Some(Control::Window(capture)),
                shared,
                _awake: awake,
            });
        }
        let control = start_wgc(&opts, &shared)?;
        Ok(Self {
            control: Some(Control::Wgc(control)),
            shared,
            _awake: awake,
        })
    }

    /// The capture thread exited (source closed or handler error), or no more pictures can come.
    pub fn is_finished(&self) -> bool {
        self.control.as_ref().is_none_or(Control::is_finished) || self.lost().is_some()
    }

    /// Why Windows Graphics Capture of a screen sends no more pictures, or a camera's cannot be
    /// used: the graphics driver restarted, of which they say nothing. The other captures end by
    /// themselves.
    fn lost(&self) -> Option<String> {
        let Some(Control::Wgc(_)) = &self.control else { return None };
        let last = self.shared.device.lock().unwrap();
        unsafe { last.as_ref()?.0.GetDeviceRemovedReason() }.err().map(|e| e.to_string())
    }

    /// Stops capturing and hands back the encoder (if recording) so it can be finalized.
    /// The error is whatever made the capture thread exit, if anything.
    pub fn stop(mut self) -> (Option<Encoder>, Option<String>) {
        let mut error = self.lost();
        if let Some(control) = self.control.take()
            && let Err(e) = control.stop()
        {
            error = Some(e);
        }
        (self.shared.encoder.lock().unwrap().take(), error)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Some(control) = self.control.take() {
            let _ = control.stop();
        }
    }
}

/// Keeps the screen on, and the PC from sleeping, while it lives: Windows turns both off when nobody
/// touches them, and a screen that is off is recorded as a frozen picture. `powercfg /requests`
/// lists it.
struct Awake(HANDLE);

impl Awake {
    fn new() -> Option<Self> {
        let mut reason: Vec<u16> = "Recording the screen\0".encode_utf16().collect();
        let context = REASON_CONTEXT {
            Version: 0, // POWER_REQUEST_CONTEXT_VERSION
            Flags: POWER_REQUEST_CONTEXT_SIMPLE_STRING,
            Reason: REASON_CONTEXT_0 {
                SimpleReasonString: PWSTR(reason.as_mut_ptr()),
            },
        };
        let request = Self(unsafe { PowerCreateRequest(&context) }.ok()?);
        for what in [PowerRequestDisplayRequired, PowerRequestSystemRequired] {
            let _ = unsafe { PowerSetRequest(request.0, what) };
        }
        Some(request)
    }
}

impl Drop for Awake {
    fn drop(&mut self) {
        // Windows takes back what was asked with it.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

fn flags(opts: &SessionOptions, shared: &Arc<Shared>) -> Flags {
    Flags {
        shared: shared.clone(),
        record: opts.record.clone(),
        fps: opts.fps,
    }
}

fn start_wgc(opts: &SessionOptions, shared: &Arc<Shared>) -> Result<CaptureControl<Handler, BoxError>, String> {
    let SourceId::Monitor(monitor) = opts.source else {
        unreachable!("windows are captured by WindowCapture")
    };
    let hdr_white = hdr_white(monitor);
    with_extras(opts.cursor, update_interval(opts.fps, monitor), |cursor, border, interval| {
        Handler::start_free_threaded(Settings::new(
            Monitor::from_raw_hmonitor(monitor as *mut _),
            cursor,
            border,
            SecondaryWindowSettings::Default,
            interval,
            DirtyRegionSettings::Default,
            color_format(hdr_white),
            (flags(opts, shared), hdr_white),
        ))
        .map_err(|e| e.to_string())
    })
}

/// Asking for fewer frames than `monitor` shows saves work, but only Windows 11 24H2 and later can
/// (where it says it can but cannot, `with_extras` goes on without).
pub fn update_interval(fps: u32, monitor: isize) -> MinimumUpdateIntervalSettings {
    if min_interval_supported() {
        MinimumUpdateIntervalSettings::Custom(frame_interval(
            fps,
            Monitor::from_raw_hmonitor(monitor as *mut _).refresh_rate().ok(),
        ))
    } else {
        MinimumUpdateIntervalSettings::Default
    }
}

/// The least time between two frames, for at least `fps` a second. They only come as the screen
/// refreshes, `refresh` times a second (some rates are told rounded down: 119 for 119.88): asked
/// for exactly 1/fps, a 144 Hz screen gave every third one, 48 a second instead of 60. So it is
/// half a refresh short of the last one that is enough.
fn frame_interval(fps: u32, refresh: Option<u32>) -> Duration {
    let fps = fps.max(1);
    // Windows says 0 or 1 for a rate it does not know.
    let refresh = refresh.filter(|&r| r > 1).unwrap_or(fps);
    let every = ((refresh + 1) / fps).max(1);
    Duration::from_secs_f64((f64::from(every) - 0.5) / f64::from(refresh))
}

/// Whether the capture can be asked for fewer frames (Windows 11 24H2 and later).
fn min_interval_supported() -> bool {
    super::sys::init_com();
    GraphicsCaptureApi::is_minimum_update_interval_supported().unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::thread;

    use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};

    use super::*;

    /// Held by the tests that put windows on top of the screen: run together, each would see the
    /// other's windows over its own.
    static ON_TOP: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn the_process_of_a_window_is_read() {
        assert_eq!(window_owner(0), None);
        let desktop = unsafe { windows::Win32::UI::WindowsAndMessaging::GetDesktopWindow() };
        assert!(window_owner(desktop.0 as isize).is_some());
    }

    /// Held by the tests that keep the screen on: one looks at what all programs keep on.
    static KEPT_ON: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// What programs have asked Windows to keep on: 1 the PC, 2 the screen.
    fn kept_on() -> u32 {
        use windows::Win32::System::Power::{CallNtPowerInformation, SystemExecutionState};
        let mut state = 0u32;
        let size = size_of::<u32>() as u32;
        unsafe { CallNtPowerInformation(SystemExecutionState, None, 0, Some((&raw mut state).cast()), size) }
            .ok()
            .unwrap();
        state & 3
    }

    #[test]
    fn recording_keeps_the_screen_on_and_lets_it_turn_off_again() {
        let _alone = KEPT_ON.lock().unwrap_or_else(|e| e.into_inner());
        let before = kept_on();
        if before == 3 {
            return eprintln!("skipped, another program keeps the screen on");
        }
        let awake = Awake::new().expect("a power request");
        assert_eq!(kept_on(), 3);
        drop(awake);
        assert_eq!(kept_on(), before);
    }

    #[test]
    fn only_a_session_that_records_keeps_the_screen_on() {
        let _alone = KEPT_ON.lock().unwrap_or_else(|e| e.into_inner());
        let record = RecordConfig {
            quality: crate::config::Quality::Medium,
            hardware: true,
            codec: crate::Codec::H264,
            resolution: crate::config::Resolution::Native,
            audio_tracks: 0,
            region: None,
        };
        for record in [None, Some(record)] {
            let records = record.is_some();
            // A window that is gone: its capture ends at once, but the session is there.
            let options = SessionOptions {
                source: SourceId::Window(0),
                fps: 30,
                cursor: false,
                record,
            };
            let session = match Session::start(options, None) {
                Ok(session) => session,
                Err(e) => return eprintln!("skipped, no graphics device: {e}"),
            };
            assert_eq!(session._awake.is_some(), records);
        }
    }

    #[test]
    fn the_executable_of_a_process_is_named() {
        let exe = std::env::current_exe().unwrap();
        assert_eq!(process_exe(std::process::id()).as_deref(), exe.file_name().and_then(|n| n.to_str()));
        assert_eq!(process_exe(u32::MAX), None, "no such process");
    }

    #[test]
    fn a_window_gives_at_least_the_frames_asked_for() {
        // How many a second come when they are let through on a refresh at least `interval` after the last.
        let given = |fps: u32, refresh: f64, interval: Duration| {
            let every = (interval.as_secs_f64() * refresh).ceil().max(1.0);
            let given = refresh / every;
            assert!(given >= f64::from(fps).min(refresh) - 0.1, "{given} at {fps} fps on {refresh} Hz");
            given
        };
        for refresh in [59.94, 60.0, 75.0, 100.0, 119.88, 120.0, 143.98, 144.0, 165.0, 240.0, 360.0] {
            for fps in [5, 30, 60, 120] {
                let given = given(fps, refresh, frame_interval(fps, Some(refresh as u32)));
                assert!(
                    given < 2.0 * f64::from(fps),
                    "far more than asked for: {given} at {fps} fps on {refresh} Hz"
                );
            }
        }
        // A rate Windows does not know.
        given(60, 75.0, frame_interval(60, None));
        given(60, 75.0, frame_interval(60, Some(1)));
    }

    #[test]
    fn the_main_screen_comes_first() {
        let Ok(primary) = Monitor::primary() else {
            return eprintln!("skipped, no screen");
        };
        assert_eq!(
            list_sources().first().map(|s| s.id),
            Some(SourceId::Monitor(primary.as_raw_hmonitor() as isize))
        );
    }

    #[test]
    fn a_window_fills_its_screen_only_alone_on_it() {
        // Its screen is duplicated instead of the window only then: another window on that screen
        // would be in the recording. Skipped where no window can show on top (a session with no
        // desktop). A full-screen window flashes for a moment.
        let _on_top = ON_TOP.lock().unwrap_or_else(|e| e.into_inner());
        use windows::Win32::Foundation::POINT;
        use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTOPRIMARY, MonitorFromPoint};
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, SW_HIDE, SW_MINIMIZE, SW_RESTORE, ShowWindow, WINDOW_EX_STYLE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
            WS_POPUP, WS_VISIBLE,
        };
        use windows::core::w;
        unsafe {
            let monitor = MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY);
            let mut info = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            assert!(GetMonitorInfoW(monitor, &mut info).as_bool());
            let m = info.rcMonitor;
            let (w, h) = (m.right - m.left, m.bottom - m.top);
            let popup = |ex: WINDOW_EX_STYLE, owner: Option<HWND>, x, y, w, h| {
                CreateWindowExW(
                    WS_EX_TOPMOST | WS_EX_TOOLWINDOW | ex,
                    w!("STATIC"),
                    w!("fills_screen test"),
                    WS_POPUP | WS_VISIBLE,
                    x,
                    y,
                    w,
                    h,
                    owner,
                    None,
                    None,
                    None,
                )
            };
            let Ok(full) = popup(WINDOW_EX_STYLE(0), None, m.left, m.top, w, h) else {
                return eprintln!("skipped, no window can be made here");
            };
            let filled = fills_screen(full);
            if filled.is_none() {
                let _ = DestroyWindow(full);
                return eprintln!("skipped, another window stays on top here");
            }
            // Its own dialog on top is part of it; so is a click-through overlay over it.
            let own = popup(WINDOW_EX_STYLE(0), Some(full), m.left + 10, m.top + 10, 200, 100).unwrap();
            let with_own = fills_screen(full);
            let _ = DestroyWindow(own);
            let overlay = popup(WS_EX_LAYERED | WS_EX_TRANSPARENT, None, m.left + 10, m.top + 10, 200, 100).unwrap();
            let with_overlay = fills_screen(full);
            let _ = DestroyWindow(overlay);
            // Another window on top, even small and in a corner, would be in the picture.
            let other = popup(WINDOW_EX_STYLE(0), None, m.right - 50, m.bottom - 50, 40, 40).unwrap();
            let with_other = fills_screen(full);
            let other_fills = fills_screen(other);
            let _ = DestroyWindow(other);
            // Reaching past the screen: into another one, or a maximized window's borders.
            let wide = popup(WINDOW_EX_STYLE(0), None, m.left - 200, m.top, w + 400, h).unwrap();
            let wide_fills = fills_screen(wide);
            let _ = DestroyWindow(wide);
            let maximized = popup(WINDOW_EX_STYLE(0), None, m.left - 8, m.top - 8, w + 16, h + 16).unwrap();
            let maximized_fills = fills_screen(maximized);
            let _ = DestroyWindow(maximized);
            let _ = ShowWindow(full, SW_MINIMIZE);
            let minimized = fills_screen(full);
            let _ = ShowWindow(full, SW_RESTORE);
            let _ = ShowWindow(full, SW_HIDE);
            let hidden = fills_screen(full);
            let _ = DestroyWindow(full);
            let closed = fills_screen(full);
            let screen = Some(monitor.0 as isize);
            assert_eq!(filled, screen);
            assert_eq!(with_own, screen);
            assert_eq!(with_overlay, screen);
            assert_eq!(with_other, None);
            assert_eq!(other_fills, None);
            assert_eq!(wide_fills, None);
            assert_eq!(maximized_fills, None);
            assert_eq!(minimized, None);
            assert_eq!(hidden, None);
            assert_eq!(closed, None);
        }
    }

    #[test]
    fn a_lost_graphics_device_ends_the_wait_for_messages() {
        thread::spawn(|| {
            let timer = unsafe { SetTimer(None, 0, 10, None) };
            let looks = std::cell::Cell::new(0);
            let lost = || {
                looks.set(looks.get() + 1);
                looks.get() == 3
            };
            assert!(!pump(|| false, lost), "taken for a window that fills its screen");
            assert_eq!(looks.get(), 3);
            assert!(pump(|| true, || false));
            let _ = unsafe { KillTimer(None, timer) };
        })
        .join()
        .unwrap();
    }

    #[test]
    fn a_capture_starts_without_what_windows_refuses() {
        use {CursorCaptureSettings as Cursor, DrawBorderSettings as Border, MinimumUpdateIntervalSettings as Interval};
        let interval = Interval::Custom(Duration::from_millis(15));
        // What starts on a Windows that refuses the calls named.
        let started = |cursor, interval, no_border: bool, no_interval: bool, no_cursor: bool| {
            with_extras(cursor, interval, |c, b, i| {
                let refused =
                    (no_border && b != Border::Default) || (no_interval && i != Interval::Default) || (no_cursor && c != Cursor::Default);
                if refused {
                    Err("No such interface supported (0x80004002)".into())
                } else {
                    Ok((c, b, i))
                }
            })
        };
        assert_eq!(
            started(true, interval, false, false, false),
            Ok((Cursor::WithCursor, Border::WithoutBorder, interval))
        );
        assert_eq!(
            started(true, interval, true, false, false),
            Ok((Cursor::WithCursor, Border::Default, interval))
        );
        assert_eq!(
            started(false, interval, false, true, false),
            Ok((Cursor::WithoutCursor, Border::WithoutBorder, Interval::Default))
        );
        // Windows 10: neither, and the pointer stays as asked.
        assert_eq!(
            started(false, interval, true, true, false),
            Ok((Cursor::WithoutCursor, Border::Default, Interval::Default))
        );
        assert_eq!(
            started(false, Interval::Default, true, true, true),
            Ok((Cursor::Default, Border::Default, Interval::Default))
        );
        // One that cannot be captured at all is told, after the plainest try.
        let mut last = None;
        let failed = with_extras(true, interval, |c, b, i| {
            last = Some((c, b, i));
            Err::<(), _>("closed".to_owned())
        });
        assert_eq!(
            (failed, last),
            (Err("closed".into()), Some((Cursor::Default, Border::Default, Interval::Default)))
        );
    }

    #[test]
    fn a_closed_window_ends_its_capture() {
        // The window then looks for a new window of the same name (a game switching to full
        // screen opens one), or says the source is gone. Skipped where windows cannot be captured.
        use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_OVERLAPPEDWINDOW, WS_VISIBLE};
        use windows::core::w;
        let window = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                w!("window capture test"),
                WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                40,
                40,
                320,
                200,
                None,
                None,
                None,
                None,
            )
        };
        let Ok(window) = window else {
            return eprintln!("skipped, no window can be made here");
        };
        let options = SessionOptions {
            source: SourceId::Window(window.0 as isize),
            fps: 30,
            cursor: false,
            record: None,
        };
        let session = match Session::start(options, None) {
            Ok(s) => s,
            Err(e) => {
                let _ = unsafe { DestroyWindow(window) };
                return eprintln!("skipped, the window cannot be captured here: {e}");
            }
        };
        thread::sleep(Duration::from_millis(300));
        assert!(!session.is_finished(), "the capture ended while its window was open");
        let _ = unsafe { DestroyWindow(window) };
        let deadline = Instant::now() + Duration::from_secs(3);
        while !session.is_finished() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        assert!(session.is_finished(), "the capture went on after its window closed");
        assert_eq!(session.stop().1, None);
    }

    #[test]
    fn asking_windows_survives_another_thread_leaving_com() {
        // Another thread keeps COM running for a while (Media Foundation, audio). Asked from a
        // thread that had not started COM itself, the answer came through that thread's COM;
        // once it ended, Windows unloaded the code behind the cached answer, and asking again
        // ran into unloaded code and crashed the process.
        let (up, is_up) = mpsc::channel();
        let (down, is_down) = mpsc::channel::<()>();
        let keeper = thread::spawn(move || unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap();
            up.send(()).unwrap();
            is_down.recv().unwrap();
            CoUninitialize();
        });
        is_up.recv().unwrap();
        let asked = thread::spawn(move || {
            let first = min_interval_supported();
            down.send(()).unwrap();
            keeper.join().unwrap();
            assert_eq!(min_interval_supported(), first);
        });
        asked.join().unwrap();
    }
}
