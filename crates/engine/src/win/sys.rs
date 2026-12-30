use crate::config::Region;
use std::ffi::OsString;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use windows::Win32::Foundation::HWND;
/// Keeps the window out of screen captures (ours and other programs').
pub fn exclude_from_capture(window: isize, exclude: bool) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE, WDA_NONE};
    // Kept out of captures, the window is missing from every picture of the desktop. Where that
    // picture is all anyone sees (a remote session, a virtual display), the window would not be
    // seen at all: there it stays capturable.
    let affinity = if exclude && !seen_through_captures(window) {
        WDA_EXCLUDEFROMCAPTURE
    } else {
        WDA_NONE
    };
    // Fails before Windows 10 2004; the window then simply stays capturable.
    unsafe { SetWindowDisplayAffinity(HWND(window as *mut _), affinity) }.is_ok() && (!exclude || affinity == WDA_EXCLUDEFROMCAPTURE)
}
pub fn screen_of(window: isize) -> (isize, bool) {
    use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromWindow};
    use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_REMOTESESSION};
    unsafe {
        (
            MonitorFromWindow(HWND(window as *mut _), MONITOR_DEFAULTTONEAREST).0 as isize,
            GetSystemMetrics(SM_REMOTESESSION) != 0,
        )
    }
}

fn seen_through_captures(window: isize) -> bool {
    use windows::Win32::Graphics::Gdi::{DISPLAY_DEVICEW, EnumDisplayDevicesW, GetMonitorInfoW, HMONITOR, MONITORINFO, MONITORINFOEXW};
    let (screen, remote) = screen_of(window);
    if remote {
        return true;
    }
    let mut info = MONITORINFOEXW {
        monitorInfo: MONITORINFO {
            cbSize: size_of::<MONITORINFOEXW>() as u32,
            ..Default::default()
        },
        ..Default::default()
    };
    if !unsafe { GetMonitorInfoW(HMONITOR(screen as *mut _), &mut info.monitorInfo) }.as_bool() {
        return false;
    }
    for index in 0.. {
        let mut device = DISPLAY_DEVICEW {
            cb: size_of::<DISPLAY_DEVICEW>() as u32,
            ..Default::default()
        };
        if !unsafe { EnumDisplayDevicesW(None, index, &mut device, 0) }.as_bool() {
            break;
        }
        if device.DeviceName == info.szDevice {
            let len = device
                .DeviceString
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(device.DeviceString.len());
            return only_captured(device.StateFlags.0, &String::from_utf16_lossy(&device.DeviceString[..len]));
        }
    }
    false
}

/// Whether a display adapter has no screen of its own: a mirroring driver, a remote session's, or a
/// virtual one (a remote-control tool, a headless display), which only its name tells. Whole words:
/// a VirtualBox adapter's picture is shown as it is.
fn only_captured(flags: u32, adapter: &str) -> bool {
    const MIRRORING_DRIVER: u32 = 0x8;
    const REMOTE: u32 = 0x0400_0000;
    flags & (MIRRORING_DRIVER | REMOTE) != 0
        || adapter.split(|c: char| !c.is_alphanumeric()).any(|word| {
            ["virtual", "indirect", "remote", "mirror"]
                .iter()
                .any(|w| word.eq_ignore_ascii_case(w))
        })
}
/// The space free for SimpleRec on the disk of `dir`, a folder that exists, in bytes.
pub fn free_space(dir: &Path) -> Option<u64> {
    use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let mut free = 0;
    unsafe { GetDiskFreeSpaceExW(&windows::core::HSTRING::from(dir.as_os_str()), Some(&mut free), None, None) }.ok()?;
    Some(free)
}
/// The event another start of SimpleRec sets to bring back this one's window; 0 when none.
static SHOW_EVENT: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);
static EXITING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// The thread waiting on that event, joined before the event is closed.
static SHOW_WAITER: std::sync::Mutex<Option<std::thread::JoinHandle<()>>> = std::sync::Mutex::new(None);

/// Whether this is the only SimpleRec running with the settings at `settings`. Started again while
/// one runs (hidden in the tray, say), it asks that one to show its window, if `show`, and returns
/// `false`.
/// A portable copy, with its own settings, runs on its own. When the event cannot be made, both
/// run, as before.
pub fn single_instance(name: &str, on_second: crate::Waker) -> bool {
    use std::sync::atomic::Ordering;
    use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError};
    use windows::Win32::System::Threading::{CreateEventW, SetEvent};
    let key = name;
    // FNV-1a: the same name in every version, unlike the standard library's hasher.
    let hash = key
        .bytes()
        .fold(0xcbf2_9ce4_8422_2325_u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3));
    let name = windows::core::HSTRING::from(format!("Local\\simplerec-{hash:016x}"));
    let Ok(event) = (unsafe { CreateEventW(None, false, false, &name) }) else {
        return true;
    };
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        unsafe {
            let _ = SetEvent(event);
            let _ = CloseHandle(event);
        }
        return false;
    }
    SHOW_EVENT.store(event.0 as isize, Ordering::Release);
    on_show_request(move || on_second());
    true
}

/// Calls `show` each time another start of SimpleRec asks for the window. The thread waits on the
/// event and costs nothing until then.
pub fn on_show_request(show: impl Fn() + Send + 'static) {
    use std::sync::atomic::Ordering;
    use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{INFINITE, WaitForSingleObject};
    let event = SHOW_EVENT.load(Ordering::Acquire);
    if event == 0 {
        return;
    }
    let waiter = std::thread::Builder::new()
        .name("show-request".into())
        .stack_size(64 * 1024)
        .spawn(move || {
            let event = HANDLE(event as *mut _);
            while unsafe { WaitForSingleObject(event, INFINITE) } == WAIT_OBJECT_0 && !EXITING.load(Ordering::Acquire) {
                show();
            }
        });
    *SHOW_WAITER.lock().unwrap_or_else(|e| e.into_inner()) = waiter.ok();
}

/// SimpleRec is closing (finishing a recording can take a while): a start from now on opens a new
/// window instead of asking this one, which would never show it.
pub fn stop_show_requests() {
    use std::sync::atomic::Ordering;
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::System::Threading::SetEvent;
    let event = SHOW_EVENT.swap(0, Ordering::AcqRel);
    if event == 0 {
        return;
    }
    let event = HANDLE(event as *mut _);
    EXITING.store(true, Ordering::Release);
    let _ = unsafe { SetEvent(event) };
    // The handle is closed once nothing waits on it any more.
    if let Some(waiter) = SHOW_WAITER.lock().unwrap_or_else(|e| e.into_inner()).take() {
        let _ = waiter.join();
    }
    let _ = unsafe { CloseHandle(event) };
}
/// Opens the folder that holds `file` in Explorer, with the file selected.
pub fn show_in_folder(file: &Path) {
    let mut arg = OsString::from("/select,");
    arg.push(quoted(file));
    let _ = explorer().raw_arg(arg).spawn();
}

/// Opens `file` with its default program.
pub fn open_file(file: &Path) {
    shell_open(file.as_os_str().into());
}

/// On a thread of its own, as the program may take a moment to answer.
fn shell_open(target: windows::core::HSTRING) {
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx};
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use windows::core::{PCWSTR, w};
    std::thread::spawn(move || unsafe {
        // What the shell asks of a thread that calls ShellExecute.
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        ShellExecuteW(None, w!("open"), &target, PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL);
    });
}

/// Explorer from the Windows folder. Found by name, it would be looked for first in tinycorder's
/// own folder, which for the portable build may be a downloads folder.
fn explorer() -> Command {
    use windows::Win32::System::SystemInformation::GetSystemWindowsDirectoryW;
    let mut dir = [0u16; 260];
    let len = unsafe { GetSystemWindowsDirectoryW(Some(&mut dir)) } as usize;
    match dir.get(..len).filter(|d| !d.is_empty()) {
        Some(dir) => Command::new(PathBuf::from(OsString::from_wide(dir)).join("explorer.exe")),
        None => Command::new("explorer"),
    }
}

/// `path` in quotes: Explorer splits its arguments at commas, which a path can hold, and a path
/// cannot hold a quote.
fn quoted(path: &Path) -> OsString {
    // Explorer opens another folder for a path with "/", which one typed in Settings may have.
    let path: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .map(|c| if c == u16::from(b'/') { u16::from(b'\\') } else { c })
        .collect();
    let mut arg = OsString::from("\"");
    arg.push(OsString::from_wide(&path));
    arg.push("\"");
    arg
}
pub fn display_path(path: &Path) -> PathBuf {
    path.to_owned()
}
pub fn init_com() {
    use std::sync::Once;
    use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoIncrementMTAUsage, CoInitializeEx};
    static KEEP_MTA: Once = Once::new();
    // The cookie would only give the usage back, which is never wanted.
    KEEP_MTA.call_once(|| {
        let _ = unsafe { CoIncrementMTAUsage() };
    });
    let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
}
pub fn explain(e: &windows::core::Error, known: &[(windows::core::HRESULT, &str)]) -> String {
    match known.iter().find(|(code, _)| *code == e.code()) {
        Some((code, text)) => format!("{text} ({code})"),
        None => e.to_string(),
    }
}
pub struct RegionBorder {
    pub at: BorderPlace,
    strips: Vec<HWND>,
}

/// Where a border goes, in pixels of the desktop: the screen and the region in it (left, top,
/// right, bottom), and how thick it is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct BorderPlace {
    screen: [i32; 4],
    region: [i32; 4],
    thick: i32,
}

impl BorderPlace {
    fn new(screen: [i32; 4], region: Region, dpi: u32) -> Option<Self> {
        let [left, top, right, bottom] = screen;
        let r = region.fit((u32::try_from(right - left).ok()?, u32::try_from(bottom - top).ok()?))?;
        let (x, y) = (left + r.x as i32, top + r.y as i32);
        // 3 points, on whole pixels.
        Some(Self {
            screen,
            region: [x, y, x + r.width as i32, y + r.height as i32],
            thick: (dpi as i32 * 3 + 48) / 96,
        })
    }

    /// The strips around the region (left, top, right, bottom), the upper and lower ones with the
    /// corners. A side of the region at the edge of the screen has none.
    fn strips(&self) -> impl Iterator<Item = [i32; 4]> {
        let Self {
            screen,
            region: [left, top, right, bottom],
            thick,
        } = *self;
        let (outer_left, outer_right) = (left - thick, right + thick);
        [
            [outer_left, top - thick, outer_right, top],
            [outer_left, bottom, outer_right, bottom + thick],
            [outer_left, top, left, bottom],
            [right, top, outer_right, bottom],
        ]
        .into_iter()
        .map(move |[l, t, r, b]| [l.max(screen[0]), t.max(screen[1]), r.min(screen[2]), b.min(screen[3])])
        .filter(|[l, t, r, b]| l < r && t < b)
    }
}

impl RegionBorder {
    pub fn new(screen: isize, region: Region) -> Option<Self> {
        Self::place(screen, region).map(Self::show)
    }

    /// Where the border of `region` of `screen` goes; `None` once the screen is gone or the region
    /// is no longer on it.
    pub fn place(screen: isize, region: Region) -> Option<BorderPlace> {
        use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, HMONITOR, MONITORINFO};
        use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
        let monitor = HMONITOR(screen as *mut _);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        unsafe { GetMonitorInfoW(monitor, &mut info) }.ok().ok()?;
        let (mut dpi, mut dpi_y) = (96, 96);
        let _ = unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut dpi_y) };
        let screen = info.rcMonitor;
        BorderPlace::new([screen.left, screen.top, screen.right, screen.bottom], region, dpi)
    }

    /// Shows it; a strip Windows cannot make is left out.
    pub fn show(at: BorderPlace) -> Self {
        Self {
            strips: at.strips().filter_map(|strip| border_strip(strip).ok()).collect(),
            at,
        }
    }
}

impl Drop for RegionBorder {
    fn drop(&mut self) {
        for &strip in &self.strips {
            let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::DestroyWindow(strip) };
        }
    }
}

fn border_strip([left, top, right, bottom]: [i32; 4]) -> windows::core::Result<HWND> {
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, LWA_ALPHA, RegisterClassW, SW_SHOWNOACTIVATE, SetLayeredWindowAttributes, ShowWindow, WNDCLASSW, WS_EX_LAYERED,
        WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
    };
    use windows::core::{PCWSTR, w};
    let instance = unsafe { GetModuleHandleW(None) }?;
    let class = w!("SimpleRecBorder");
    let window_class = WNDCLASSW {
        lpfnWndProc: Some(border_procedure),
        hInstance: instance.into(),
        lpszClassName: class,
        ..Default::default()
    };
    // Fails once the class is registered, which is fine.
    unsafe { RegisterClassW(&window_class) };
    // Never activated, and the mouse goes through it.
    let style = WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED | WS_EX_TRANSPARENT;
    let (width, height) = (right - left, bottom - top);
    unsafe {
        let window = CreateWindowExW(
            style,
            class,
            PCWSTR::null(),
            WS_POPUP,
            left,
            top,
            width,
            height,
            None,
            None,
            Some(instance.into()),
            None,
        )?;
        // A layered window shows nothing until it is told how opaque it is.
        let _ = SetLayeredWindowAttributes(window, Default::default(), 255, LWA_ALPHA);
        exclude_from_capture(window.0 as isize, true);
        let _ = ShowWindow(window, SW_SHOWNOACTIVATE);
        Ok(window)
    }
}

unsafe extern "system" fn border_procedure(
    window: HWND,
    message: u32,
    wparam: windows::Win32::Foundation::WPARAM,
    lparam: windows::Win32::Foundation::LPARAM,
) -> windows::Win32::Foundation::LRESULT {
    use windows::Win32::Foundation::{COLORREF, LRESULT, RECT};
    use windows::Win32::Graphics::Gdi::{DC_BRUSH, FillRect, GetStockObject, HBRUSH, HDC, SetDCBrushColor};
    use windows::Win32::UI::WindowsAndMessaging::{DefWindowProcW, GetClientRect, WM_CLOSE, WM_ERASEBKGND};
    match message {
        WM_ERASEBKGND => {}
        // An installer asks every window to close (see `notice_installers`): the recording may go on.
        WM_CLOSE => return LRESULT(0),
        _ => return unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
    let dc = HDC(wparam.0 as *mut _);
    let mut area = RECT::default();
    unsafe {
        let _ = GetClientRect(window, &mut area);
        // The red of the recording's dot (#E33B57).
        SetDCBrushColor(dc, COLORREF(0x57_3B_E3));
        FillRect(dc, &area, HBRUSH(GetStockObject(DC_BRUSH).0));
    }
    LRESULT(1)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_virtual_screen_is_told_from_a_real_one() {
        for name in [
            "GameViewer Virtual Display Adapter",
            "Microsoft Remote Display Adapter",
            "Virtual Display Driver",
        ] {
            assert!(only_captured(0x5, name), "{name}");
        }
        for name in [
            "Intel(R) UHD Graphics",
            "NVIDIA GeForce RTX 3050 Laptop GPU",
            "VirtualBox Graphics Adapter (WDDM)",
            "",
        ] {
            assert!(!only_captured(0x5, name), "{name}");
        }
        assert!(only_captured(0x5 | 0x8, "a mirroring driver") && only_captured(0x5 | 0x0400_0000, "a remote session's"));
    }

    #[test]
    fn a_known_error_is_said_plainly_with_its_code() {
        use windows::Win32::Foundation::{E_ACCESSDENIED, E_FAIL};
        let known = [(E_ACCESSDENIED, "no access")];
        assert_eq!(explain(&E_ACCESSDENIED.into(), &known), "no access (0x80070005)");
        // Any other keeps Windows' own words.
        let other = windows::core::Error::from(E_FAIL);
        assert_eq!(explain(&other, &known), other.to_string());
    }
    #[test]
    fn the_region_border_is_never_on_the_region_nor_off_its_screen() {
        // A second screen, left of the first one.
        let screen = [-1920, 100, 0, 1180];
        let place = |x, y, width, height, dpi| BorderPlace::new(screen, Region { x, y, width, height }, dpi);
        let strips = |place: Option<BorderPlace>| place.unwrap().strips().collect::<Vec<_>>();
        assert_eq!(
            strips(place(100, 200, 600, 400, 96)),
            [
                [-1823, 297, -1217, 300],
                [-1823, 700, -1217, 703],
                [-1823, 300, -1820, 700],
                [-1220, 300, -1217, 700]
            ]
        );
        // A vertical region, as high as the screen: a line at each side.
        assert_eq!(
            strips(place(656, 0, 608, 1080, 144)),
            [[-1269, 100, -1264, 1180], [-656, 100, -651, 1180]]
        );
        // The whole screen has no border, and a region off a screen made smaller has no place.
        assert!(strips(place(0, 0, 1920, 1080, 96)).is_empty());
        assert_eq!(place(1920, 0, 600, 400, 96), None);
        for (x, y) in [(0, 0), (1, 1), (2, 500), (1318, 679), (1320, 680)] {
            let place = place(x, y, 600, 400, 192).unwrap();
            for [l, t, r, b] in place.strips() {
                let [left, top, right, bottom] = place.region;
                assert!(r <= left || l >= right || b <= top || t >= bottom, "{x},{y}: over the region");
                assert!(
                    l >= screen[0] && t >= screen[1] && r <= screen[2] && b <= screen[3],
                    "{x},{y}: off the screen"
                );
            }
        }
    }
    #[test]
    fn explorer_is_started_from_the_windows_folder_with_the_path_in_quotes() {
        let program = PathBuf::from(explorer().get_program());
        assert!(
            program.is_absolute() && program.ends_with("explorer.exe") && program.exists(),
            "{program:?}"
        );
        // Unquoted, Explorer took the part before the comma for the folder.
        assert_eq!(
            quoted(Path::new(r"D:\Videos, games\a.mp4")),
            OsString::from(r#""D:\Videos, games\a.mp4""#)
        );
        assert_eq!(
            quoted(Path::new(r"D:/Videos/games\a.mp4")),
            OsString::from(r#""D:\Videos\games\a.mp4""#)
        );
    }
}
