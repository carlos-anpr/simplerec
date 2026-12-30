//! H.264 / HEVC encoder producing constant-frame-rate MP4.
//!
//! Windows Graphics Capture only delivers frames when the screen changes, so the capture side
//! draws into a GPU "canvas" texture. A producer
//! thread converts the canvas to NV12 at the output size every 1/fps of recording time and
//! queues it; the hardware encoder of the same GPU takes frames from the queue (see `mf`), and
//! the encoded packets are written to the MP4 (see `fmp4`).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_BOX, D3D11_QUERY_DESC, D3D11_QUERY_EVENT, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11Query, ID3D11RenderTargetView, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
use windows::core::{BOOL, Interface};

use crate::capture::{Placement, placement};

use super::mf::{AAC_BITRATE, Aac, Converter, Media, Scaler, VideoEncoder, VideoEvent};
use crate::fmp4::{Format, Mp4};
use crate::media::{self, Audio, Clock, Packet, TICKS_PER_SECOND};

/// Queued NV12 frames (200 ms at 60 fps, about 3 MB each at 1080p), made as they are first
/// needed. If the encoder falls further behind, the oldest queued frame is dropped and counted
/// as lagged.
const FRAME_TEXTURES: usize = 12;
/// Frames given to a hardware encoder and not encoded yet, at most: a few at once, so that a game
/// holding up the GPU holds up all of them together and not each in turn. A busy one would take
/// many more, which could then not be written again.
const IN_FLIGHT: usize = 4;
/// How long a conversion is waited for: Windows restarts a GPU that does not answer for 2 s.
const CONVERT_WAIT: Duration = Duration::from_secs(1);
/// How long stopping waits for the encoding threads: draining the encoder takes well under a
/// second.
const STOP_WAIT: Duration = Duration::from_secs(10);

pub struct EncoderSettings {
    pub input: (u32, u32),
    pub output: (u32, u32),
    pub fps: u32,
    pub bitrate: u32,
    /// Audio tracks to encode: none, the mix, or the mix and each source on its own.
    pub audio_tracks: usize,
    pub hardware: bool,
    pub codec: crate::Codec,
}

/// A scaler and the frame size it was made for; no scaler if the GPU cannot scale.
type SizedScaler = ((u32, u32), Option<Com<Scaler>>);

/// COM pointer used from several threads; D3D11 devices are free-threaded and the
/// immediate context is multithread-protected (see `capture::keep_last_frame`).
#[derive(Clone)]
pub struct Com<T>(pub T);
unsafe impl<T> Send for Com<T> {}
unsafe impl<T> Sync for Com<T> {}

pub type Outputs = media::Outputs<Mp4>;
/// The picture being recorded: the capture, at the capture (or region) size.
struct Canvas {
    texture: Com<ID3D11Texture2D>,
    target: Com<ID3D11RenderTargetView>,
    context: Com<ID3D11DeviceContext>,
    converter: Com<Converter>,
    /// For each NV12 slot, signals when the GPU has finished the conversion into it.
    converted: Vec<Com<ID3D11Query>>,
    /// Set once the first frame has been drawn.
    ready: AtomicBool,
    /// Counts what is drawn on the canvas (a frame), under `lock`: a frame due when
    /// it has not changed since the last conversion is that conversion again.
    drawn: AtomicU64,
    /// Keeps each group of GPU commands (a frame, or a conversion) together.
    lock: Mutex<()>,
}

impl Canvas {
    /// Has the GPU convert the canvas into NV12 frame `slot`, without waiting for it: a game that
    /// fills the GPU can hold it back for longer than a frame lasts, and the next ones would be
    /// lost. `wait_converted` waits before the encoder gets it. A GPU that cannot convert fails
    /// the recording: its frames would be empty (green). Returns `drawn` as it is converted.
    fn convert(&self, slot: usize) -> windows::core::Result<u64> {
        let ctx = &self.context.0;
        let _gpu = self.lock.lock().unwrap();
        let drawn = self.drawn.load(Ordering::Relaxed);
        self.converter.0.convert(slot)?;
        unsafe {
            ctx.End(&self.converted[slot].0);
            ctx.Flush();
        }
        Ok(drawn)
    }

    /// Waits until the GPU has converted frame `slot`: the hardware encoder reads it on another
    /// GPU engine, without waiting for this context, so handing it over earlier showed up as
    /// half-drawn frames. `false` if it took longer than `CONVERT_WAIT`: the slot may still hold
    /// an older picture.
    fn wait_converted(&self, slot: usize) -> windows::core::Result<bool> {
        let deadline = Instant::now() + CONVERT_WAIT;
        loop {
            let mut done = BOOL(0);
            unsafe {
                self.context
                    .0
                    .GetData(&self.converted[slot].0, Some((&raw mut done).cast()), size_of::<BOOL>() as u32, 0)?
            };
            if done.as_bool() {
                return Ok(true);
            }
            if Instant::now() >= deadline {
                return Ok(false);
            }
            thread::sleep(Duration::from_millis(1));
        }
    }
}

struct Inner {
    canvas: Canvas,
    clock: Arc<Clock>,
    /// Set when the encoder is running; the clock starts then.
    started: Arc<AtomicBool>,
    /// Frames handed to the encoder.
    encoded: AtomicU64,
    /// Frame slots skipped because the machine or the encoder fell behind real time.
    lagged: AtomicU64,
    stop: AtomicBool,
    fps: u64,
    queue: Mutex<FrameQueue>,
    queued: Condvar,
    output: Arc<Mutex<Outputs>>,
    /// Name of the H.264 encoder in use, for diagnostics.
    name: Mutex<String>,
}

pub struct Encoder {
    inner: Arc<Inner>,
    /// PCM blocks for the audio thread, with their track.
    audio_tx: Option<Sender<(u8, Vec<u8>)>>,
    threads: Vec<JoinHandle<()>>,
    input: (u32, u32),
    device: Com<ID3D11Device>,
    /// For frames of another size than the recording (a resized window).
    scaler: Mutex<Option<SizedScaler>>,
    /// Dropped last, after everything that uses Media Foundation.
    _media: Media,
}

impl Encoder {
    /// Creates the encoder and starts `clock` (setting `started`); from then on the clock
    /// drives both video and audio.
    pub fn new(
        device: &ID3D11Device,
        s: EncoderSettings,
        clock: Arc<Clock>,
        started: Arc<AtomicBool>,
        outputs: Arc<Mutex<Outputs>>,
    ) -> Result<Self, String> {
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let media = Media::start().map_err(|e| e.to_string())?;
        Self::create(device, s, clock, started, outputs, media)
    }

    fn create(
        device: &ID3D11Device,
        s: EncoderSettings,
        clock: Arc<Clock>,
        started: Arc<AtomicBool>,
        outputs: Arc<Mutex<Outputs>>,
        media: Media,
    ) -> Result<Self, String> {
        let fps = s.fps.max(1);
        let video = VideoEncoder::new(device, s.output, fps, s.bitrate, s.hardware, s.codec)
            .map_err(|e| format!("No se pudo iniciar el codificador {:?}: {}", s.codec, e))?;
        let aacs = (0..s.audio_tracks)
            .map(|_| Aac::new().map(Com))
            .collect::<windows::core::Result<Vec<_>>>()
            .map_err(|e| e.to_string())?;
        let audio = (!aacs.is_empty()).then(|| Audio {
            format: Format::aac(AAC_BITRATE),
            tracks: aacs.len(),
        });
        outputs.lock().unwrap().set_audio_format(audio);
        let canvas = create_canvas(device, s.input, s.output)?;
        // Frames in memory are for the software encoder, should the card's have started.
        if canvas.converter.0.in_memory() && s.codec == crate::Codec::Hevc {
            return Err("La GPU no permite convertir a NV12 para HEVC".into());
        }
        let software = if canvas.converter.0.in_memory() {
            video.software_instead(device, fps, s.bitrate)
        } else {
            None
        };
        let video = software.unwrap_or(video);
        let name = Mutex::new(video.name.clone());
        let inner = Arc::new(Inner {
            canvas,
            clock,
            started,
            encoded: AtomicU64::new(0),
            lagged: AtomicU64::new(0),
            stop: AtomicBool::new(false),
            fps: fps as u64,
            queue: Mutex::new(FrameQueue::default()),
            queued: Condvar::new(),
            output: outputs,
            name,
        });

        let mut threads: Vec<JoinHandle<()>> = Vec::new();
        // A thread that cannot be started stops those already running, which would otherwise
        // hold the hardware encoder and the GPU device for good.
        let spawn = |threads: &mut Vec<JoinHandle<()>>, name: &str, work: Box<dyn FnOnce() + Send>| match thread::Builder::new()
            .name(name.into())
            .spawn(work)
        {
            Ok(t) => {
                threads.push(t);
                Ok(())
            }
            Err(e) => {
                inner.stop.store(true, Ordering::Release);
                inner.queued.notify_all();
                for t in threads.drain(..) {
                    let _ = t.join();
                }
                Err(e.to_string())
            }
        };
        let video = Com(video);
        let (gpu, bitrate) = (Com(device.clone()), s.bitrate);
        spawn(
            &mut threads,
            "video-encoder",
            Box::new({
                let inner = inner.clone();
                move || encode_video(&inner, video, &gpu, bitrate)
            }),
        )?;
        spawn(
            &mut threads,
            "video-frames",
            Box::new({
                let inner = inner.clone();
                move || produce_frames(&inner)
            }),
        )?;
        let (audio_tx, audio_rx) = mpsc::channel();
        if !aacs.is_empty() {
            spawn(
                &mut threads,
                "audio-encoder",
                Box::new({
                    let inner = inner.clone();
                    move || encode_audio(&inner, aacs, audio_rx)
                }),
            )?;
        }

        Ok(Self {
            inner,
            audio_tx: (s.audio_tracks > 0).then_some(audio_tx),
            threads,
            input: s.input,
            device: Com(device.clone()),
            scaler: Mutex::new(None),
            _media: media,
        })
    }

    /// Draws a captured frame onto the canvas (capture thread only):
    /// the part of it starting at `region`'s origin, or all of it, scaled to fit if the source
    /// changed size (a resized window).
    pub fn push_frame(&self, source: &ID3D11Texture2D, (w, h): (u32, u32), region: Option<(u32, u32)>) {
        let canvas = &self.inner.canvas;
        let (ctx, dst) = (&canvas.context.0, &canvas.texture.0);
        let _gpu = canvas.lock.lock().unwrap();
        unsafe {
            let placement = placement((w, h), self.input, region);
            if placement == Placement::Copy {
                ctx.CopyResource(dst, source);
            } else if placement == Placement::Scale && self.draw_scaled(source, (w, h)) {
            } else {
                // A region, an odd-sized frame, or a resized window the GPU cannot scale: crop,
                // padding with black what is missing.
                let (left, top) = if let Placement::Crop(origin) = placement { origin } else { (0, 0) };
                let (right, bottom) = ((left + self.input.0).min(w), (top + self.input.1).min(h));
                if (right.saturating_sub(left), bottom.saturating_sub(top)) != self.input {
                    ctx.ClearRenderTargetView(&canvas.target.0, &[0.0, 0.0, 0.0, 1.0]);
                }
                if right > left && bottom > top {
                    let region = D3D11_BOX {
                        left,
                        top,
                        front: 0,
                        right,
                        bottom,
                        back: 1,
                    };
                    ctx.CopySubresourceRegion(dst, 0, 0, 0, 0, source, 0, Some(&region));
                }
            }
            ctx.Flush();
        }
        canvas.drawn.fetch_add(1, Ordering::Release);
        canvas.ready.store(true, Ordering::Release);
    }

    /// Draws a `size`-sized frame onto the canvas, placed by Stretch to 16:9 when on; false if
    /// the GPU cannot. The scaler is made again only when the size changes.
    fn draw_scaled(&self, source: &ID3D11Texture2D, size: (u32, u32)) -> bool {
        let mut scaler = self.scaler.lock().unwrap();
        if scaler.as_ref().is_none_or(|(made_for, _)| *made_for != size) {
            let canvas = &self.inner.canvas.texture.0;
            let made = Scaler::new(&self.device.0, canvas, size, self.input, fit(size, self.input))
                .ok()
                .map(Com);
            *scaler = Some((size, made));
        }
        let Some((_, Some(scaler))) = scaler.as_ref() else { return false };
        scaler.0.draw(&self.inner.canvas.context.0, source).is_ok()
    }

    pub fn name(&self) -> String {
        self.inner.name.lock().unwrap().clone()
    }

    /// A block of 16-bit PCM for audio track `track` (see `audio::Mixer`).
    pub fn push_audio(&self, track: u8, pcm: Vec<u8>) {
        if let Some(tx) = &self.audio_tx {
            let _ = tx.send((track, pcm));
        }
    }

    /// (frames encoded, frame slots skipped because the machine fell behind).
    pub fn stats(&self) -> (u64, u64) {
        (
            self.inner.encoded.load(Ordering::Relaxed),
            self.inner.lagged.load(Ordering::Relaxed),
        )
    }

    /// Ends both streams; what was being recorded still has to be finished.
    pub fn drain(&mut self) {
        self.stop_threads();
    }

    fn stop_threads(&mut self) {
        self.audio_tx = None;
        self.inner.stop.store(true, Ordering::Release);
        self.inner.queued.notify_all();
        // A hardware encoder that stops answering (a hung driver) would keep its thread waiting
        // for good, and with it the end of the recording and SimpleRec's exit. After a while it is
        // left behind, and the file is finished with what was written.
        let deadline = Instant::now() + STOP_WAIT;
        while self.threads.iter().any(|t| !t.is_finished()) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        for t in self.threads.drain(..).filter(JoinHandle::is_finished) {
            let _ = t.join();
        }
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        if !self.threads.is_empty() {
            self.stop_threads();
            if let Some(file) = self.inner.output.lock().unwrap().take_file() {
                let _ = file.finish();
            }
        }
    }
}

/// Where a `picture`-sized frame goes on a `canvas`-sized one: scaled down to fit, never up
/// (so text stays sharp), and centred.
fn fit((w, h): (u32, u32), (cw, ch): (u32, u32)) -> RECT {
    let (w, h, cw, ch) = (u64::from(w.max(1)), u64::from(h.max(1)), u64::from(cw), u64::from(ch));
    let (fw, fh) = if w <= cw && h <= ch {
        (w, h)
    } else if cw * h <= ch * w {
        (cw, h * cw / w)
    } else {
        (w * ch / h, ch)
    };
    let (left, top) = ((cw - fw) / 2, (ch - fh) / 2);
    RECT {
        left: left as i32,
        top: top as i32,
        right: (left + fw) as i32,
        bottom: (top + fh) as i32,
    }
}

/// The canvas, and its converter to what the encoder takes. A graphics driver that cannot convert
/// it (no proper driver, or a card too old for one) says so, not only its error code.
fn create_canvas(device: &ID3D11Device, size: (u32, u32), output: (u32, u32)) -> Result<Canvas, String> {
    let (texture, target, converted, context) = canvas_texture(device, size).map_err(|e| e.to_string())?;
    let converter = Converter::new(device, &texture, size, output, FRAME_TEXTURES)
        .map_err(|e| format!("el controlador gráfico no puede convertir el vídeo: {}", e))?;
    Ok(Canvas {
        texture: Com(texture),
        target: Com(target),
        context: Com(context),
        converter: Com(converter),
        converted,
        ready: AtomicBool::new(false),
        drawn: AtomicU64::new(0),
        lock: Mutex::new(()),
    })
}

/// The canvas's texture, the view to draw into it, the queries that tell when each slot's
/// conversion is done and the device's immediate context.
fn canvas_texture(
    device: &ID3D11Device,
    (w, h): (u32, u32),
) -> windows::core::Result<(ID3D11Texture2D, ID3D11RenderTargetView, Vec<Com<ID3D11Query>>, ID3D11DeviceContext)> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let mut texture = None;
    let mut target = None;
    let mut converted = Vec::new();
    unsafe {
        // Capture, the frame producer, the encoder and the window all use this device's immediate
        // context: safe only with its own lock on. Turned on here, not left to the screenshot copy
        // that also needs it, whose failure is ignored.
        let _ = device
            .GetImmediateContext()?
            .cast::<ID3D11Multithread>()?
            .SetMultithreadProtected(true);
        device.CreateTexture2D(&desc, None, Some(&mut texture))?;
        let texture = texture.as_ref().expect("CreateTexture2D returned no texture");
        device.CreateRenderTargetView(texture, None, Some(&mut target))?;
        for _ in 0..FRAME_TEXTURES {
            let mut query = None;
            device.CreateQuery(
                &D3D11_QUERY_DESC {
                    Query: D3D11_QUERY_EVENT,
                    MiscFlags: 0,
                },
                Some(&mut query),
            )?;
            converted.push(Com(query.expect("CreateQuery returned no query")));
        }
    }
    Ok((
        texture.expect("CreateTexture2D returned no texture"),
        target.expect("CreateRenderTargetView returned no view"),
        converted,
        unsafe { device.GetImmediateContext()? },
    ))
}

/// The video thread: every 1/fps of recording time, converts the canvas into the queue. A
/// canvas nothing was drawn on since the last conversion (a still screen sends no frames) is
/// queued again from that conversion's slot: the same picture, without converting it again.
fn produce_frames(inner: &Inner) {
    let fps = inner.fps;
    let mut n = 0u64;
    // `drawn` at the last conversion, and its slot.
    let mut last: Option<(u64, usize)> = None;
    while !inner.stop.load(Ordering::Acquire) {
        if !inner.started.load(Ordering::Acquire) || !inner.canvas.ready.load(Ordering::Acquire) {
            thread::sleep(Duration::from_millis(1));
            continue;
        }
        // Read once started: the clock is restarted then.
        let now = inner.clock.elapsed();
        let due = Duration::from_nanos(n * 1_000_000_000 / fps);
        if now < due {
            // Straight to the frame due, but at most 100 ms at a time, so a stop is seen soon.
            thread::sleep((due - now).min(Duration::from_millis(100)));
            continue;
        }
        // Descheduled for more than a frame: skip ahead rather than drift from real time.
        let current = (now.as_nanos() * fps as u128 / 1_000_000_000) as u64;
        if current > n + 1 {
            inner.lagged.fetch_add(current - n, Ordering::Relaxed);
            n = current;
        }
        let unchanged = last.filter(|&(drawn, _)| drawn == inner.canvas.drawn.load(Ordering::Acquire));
        let slot = if let Some((_, slot)) = unchanged {
            let dropped = inner.queue.lock().unwrap().make_room();
            inner.lagged.fetch_add(dropped, Ordering::Relaxed);
            slot
        } else {
            let (slot, dropped) = inner.queue.lock().unwrap().free_slot();
            inner.lagged.fetch_add(dropped, Ordering::Relaxed);
            match inner.canvas.convert(slot) {
                Ok(drawn) => last = Some((drawn, slot)),
                Err(e) => {
                    inner.output.lock().unwrap().record_error(cannot_convert(&e));
                    break;
                }
            }
            slot
        };
        inner.queue.lock().unwrap().frames.push_back((n, slot));
        inner.queued.notify_one();
        n += 1;
    }
    inner.queued.notify_all();
}

fn cannot_convert(e: &windows::core::Error) -> String {
    format!("{}: {e}", "la GPU no pudo convertir la imagen")
}

/// Frames waiting for the encoder, and which NV12 slot each one is in.
#[derive(Default)]
struct FrameQueue {
    /// (frame number, NV12 slot), oldest first.
    frames: VecDeque<(u64, usize)>,
    /// Those the encoder took and has not encoded yet: it may still be reading them.
    taken: VecDeque<(u64, usize)>,
}

impl FrameQueue {
    /// The first slot no queued or taken frame uses, dropping the oldest queued frames if the
    /// encoder is that far behind; also how many were dropped. The first, so that while the
    /// encoder keeps up the same few are used (and only those are made).
    fn free_slot(&mut self) -> (usize, u64) {
        let dropped = self.make_room();
        let slot = (0..FRAME_TEXTURES)
            .find(|slot| !self.taken.iter().chain(&self.frames).any(|(_, s)| s == slot))
            .expect("with at most FRAME_TEXTURES - 1 slots in use, one is free");
        (slot, dropped)
    }

    /// Drops the oldest queued frames while there are too many to queue one more; how many.
    fn make_room(&mut self) -> u64 {
        let mut dropped = 0;
        while self.frames.len() + self.taken.len() >= FRAME_TEXTURES {
            self.frames.pop_front();
            dropped += 1;
        }
        dropped
    }

    /// The oldest queued frame, for the encoder.
    fn take(&mut self) -> Option<(u64, usize)> {
        let frame = self.frames.pop_front()?;
        self.taken.push_back(frame);
        // One that needs more at once leaves room for the next frames all the same.
        if self.taken.len() > FRAME_TEXTURES - 2 {
            self.taken.pop_front();
        }
        Some(frame)
    }

    /// Frame `n` is encoded, and so are those before it: their slots can be written again.
    fn encoded(&mut self, n: u64) {
        while self.taken.pop_front_if(|(taken, _)| *taken <= n).is_some() {}
    }
}

/// The next queued frame, converted; once stopped and empty, `None`.
fn next_frame(inner: &Inner) -> windows::core::Result<Option<(u64, usize)>> {
    while let Some((n, slot)) = next_queued(inner) {
        if inner.canvas.wait_converted(slot)? {
            return Ok(Some((n, slot)));
        }
        inner.queue.lock().unwrap().taken.pop_back();
        inner.lagged.fetch_add(1, Ordering::Relaxed);
    }
    Ok(None)
}

/// The next queued frame, which the GPU may still be converting; once stopped and empty, `None`.
fn next_queued(inner: &Inner) -> Option<(u64, usize)> {
    let mut queue = inner.queue.lock().unwrap();
    loop {
        if let Some(frame) = queue.take() {
            return Some(frame);
        }
        if inner.stop.load(Ordering::Acquire) {
            return None;
        }
        queue = inner.queued.wait_timeout(queue, Duration::from_millis(20)).unwrap().0;
    }
}

/// The video-encoder thread. A hardware encoder can start and then fail at its first frames (a
/// graphics driver that says it can encode and cannot): nothing is recorded yet, so Windows'
/// software encoder goes on in its place.
fn encode_video(inner: &Inner, video: Com<VideoEncoder>, device: &Com<ID3D11Device>, bitrate: u32) {
    let video = video.0;
    let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    // Time starts now, so encoder start-up is not counted as lag.
    inner.clock.restart();
    inner.started.store(true, Ordering::Release);
    let Err(failed) = feed(inner, &video) else { return };
    let software = if failed.recorded {
        None
    } else {
        video.software_instead(&device.0, inner.fps as u32, bitrate)
    };
    // Shut down first: a failed one could hold on to the frames.
    drop(video);
    let failed = match software {
        Some(software) => {
            let mut name = inner.name.lock().unwrap();
            *name = format!("{} (falló {}: {})", software.name, *name, failed.error);
            drop(name);
            feed(inner, &software).err()
        }
        None => Some(failed),
    };
    if let Some(failed) = failed {
        inner.output.lock().unwrap().record_error(failed.error);
    }
}

/// Why an encoder stopped before it was told to.
struct Failed {
    error: String,
    /// Whether it had encoded anything: another encoder could not go on with the same file.
    recorded: bool,
}

/// Feeds queued frames to the encoder and passes its packets on, until the end of the recording.
fn feed(inner: &Inner, video: &VideoEncoder) -> Result<(), Failed> {
    let fps = inner.fps as i64;
    let time = |n: u64| n as i64 * TICKS_PER_SECOND / fps;
    let mut draining = false;
    let mut recorded = false;
    // Frames the encoder has asked for and not been given yet, those given, and how many it may
    // have at once.
    let (mut wanted, mut given, mut most) = (0, 0, usize::MAX);
    // Those a failed encoder took.
    inner.queue.lock().unwrap().taken.clear();
    loop {
        // The encoder would not ask again after an error: stop, keeping what was encoded.
        let failed = |e: windows::core::Error| Failed {
            error: e.to_string(),
            recorded,
        };
        if wanted > 0 && !draining && inner.queue.lock().unwrap().taken.len() < most {
            wanted -= 1;
            // Not the encoder's fault: another one would get no pictures either.
            match next_frame(inner).map_err(|e| Failed {
                error: cannot_convert(&e),
                recorded: true,
            })? {
                Some((n, slot)) => {
                    if inner.output.lock().unwrap().take_keyframe_request() {
                        video.force_keyframe();
                    }
                    let frame = inner.canvas.converter.0.frame(slot).map_err(failed)?;
                    video.push(&frame, time(n), TICKS_PER_SECOND / fps).map_err(failed)?;
                    given += 1;
                    inner.encoded.fetch_add(1, Ordering::Relaxed);
                }
                None => {
                    draining = true;
                    if video.drain().is_err() {
                        return Ok(());
                    }
                }
            }
            continue;
        }
        match video.next_event().map_err(failed)? {
            VideoEvent::NeedInput => wanted += 1,
            VideoEvent::HaveOutput => match video.pull() {
                Ok(Some(packet)) => {
                    // Not before: it may need more than `IN_FLIGHT` for its first one, and would
                    // wait for them for good.
                    if !recorded && video.hardware() {
                        most = given.max(IN_FLIGHT);
                    }
                    recorded = true;
                    inner
                        .queue
                        .lock()
                        .unwrap()
                        .encoded(((packet.time * fps + TICKS_PER_SECOND / 2) / TICKS_PER_SECOND) as u64);
                    inner.output.lock().unwrap().video(packet, || video.format());
                }
                Ok(None) => {}
                // Asking again would fail the same way, forever on the software encoder.
                Err(e) => return Err(failed(e)),
            },
            VideoEvent::Drained => return Ok(()),
            VideoEvent::Other => {}
        }
    }
}

/// Encodes the mixer's PCM to AAC until the encoder is finished.
/// The audio thread: encodes each track's PCM blocks with that track's encoder.
fn encode_audio(inner: &Inner, aacs: Vec<Com<Aac>>, rx: Receiver<(u8, Vec<u8>)>) {
    let mut aacs: Vec<Aac> = aacs.into_iter().map(|a| a.0).collect();
    let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    let tagged = |track: u8, packets: Vec<Packet>| packets.into_iter().map(|p| Packet { track, ..p }).collect();
    for (track, pcm) in rx {
        let Some(aac) = aacs.get_mut(usize::from(track)) else { continue };
        match aac.encode(&pcm) {
            Ok(packets) => inner.output.lock().unwrap().audio(tagged(track, packets)),
            Err(e) => {
                inner.output.lock().unwrap().record_error(e.to_string());
            }
        }
    }
    for (track, aac) in (0..).zip(&mut aacs) {
        if let Ok(packets) = aac.drain() {
            inner.output.lock().unwrap().audio(tagged(track, packets));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(r: RECT) -> (i32, i32, i32, i32) {
        (r.left, r.top, r.right, r.bottom)
    }

    #[test]
    fn the_canvas_turns_on_the_device_lock_itself() {
        use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
        use windows::Win32::Graphics::Direct3D11::{D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice};
        unsafe {
            let mut device = None;
            let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT;
            if D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                Default::default(),
                flags,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                None,
            )
            .is_err()
            {
                return eprintln!("skipped, no GPU");
            }
            let device = device.unwrap();
            let lock = device.GetImmediateContext().unwrap().cast::<ID3D11Multithread>().unwrap();
            // As when the screenshot copy, which used to be the only one to turn it on, failed.
            assert!(!lock.GetMultithreadProtected().as_bool());
            if let Err(e) = create_canvas(&device, (320, 180), (320, 180)) {
                return eprintln!("skipped, no GPU video processor: {e}");
            }
            assert!(lock.GetMultithreadProtected().as_bool());
        }
    }

    /// The slots an encoder has, for the tests below: it takes up to `IN_FLIGHT` frames and
    /// encodes them in order, none while it is `busy`.
    fn encode_some(queue: &mut FrameQueue, holds: &mut VecDeque<(u64, usize)>, busy: bool) {
        if !busy {
            for _ in 0..2 {
                if let Some((n, _)) = holds.pop_front() {
                    queue.encoded(n);
                }
            }
        }
        while holds.len() < IN_FLIGHT
            && let Some(frame) = queue.take()
        {
            holds.push_back(frame);
        }
    }

    fn assert_free(slot: usize, n: u64, queue: &FrameQueue, holds: &VecDeque<(u64, usize)>) {
        assert!(!queue.frames.iter().any(|&(_, s)| s == slot), "frame {n}: slot {slot} is queued");
        assert!(!holds.iter().any(|&(_, s)| s == slot), "frame {n}: slot {slot} is still being read");
    }

    #[test]
    fn a_slot_is_never_reused_while_queued_or_in_flight() {
        // The encoder falls behind for 20 frames (the queue fills and drops), then catches up.
        let (mut queue, mut holds) = (FrameQueue::default(), VecDeque::new());
        let mut lost = 0;
        for n in 0..2000u64 {
            let (slot, dropped) = queue.free_slot();
            lost += dropped;
            assert_free(slot, n, &queue, &holds);
            queue.frames.push_back((n, slot));
            encode_some(&mut queue, &mut holds, n / 20 % 2 == 0);
        }
        assert!((1..1000).contains(&lost), "{lost} frames dropped");
    }

    #[test]
    fn an_encoder_that_keeps_up_uses_as_few_slots_as_it_holds() {
        // Each frame is taken as soon as it is queued and encoded before the next one: only these
        // slots' textures are ever made.
        for held in 1..=IN_FLIGHT {
            let mut queue = FrameQueue::default();
            let mut used = std::collections::BTreeSet::new();
            for n in 0..1000u64 {
                let (slot, dropped) = queue.free_slot();
                assert_eq!(dropped, 0);
                used.insert(slot);
                queue.frames.push_back((n, slot));
                queue.take();
                if let Some(done) = (n + 1).checked_sub(held as u64) {
                    queue.encoded(done);
                }
            }
            assert_eq!(used, (0..held).collect());
        }
    }

    #[test]
    fn an_encoder_that_never_gives_frames_back_leaves_room_for_the_next() {
        let mut queue = FrameQueue::default();
        for n in 0..100u64 {
            let (slot, dropped) = queue.free_slot();
            assert_eq!(dropped, 0, "frame {n}");
            queue.frames.push_back((n, slot));
            assert_eq!(queue.take(), Some((n, slot)));
        }
    }

    #[test]
    fn a_slot_queued_again_for_an_unchanged_canvas_is_not_overwritten() {
        // As the frame producer does: the canvas changes every 7th frame, and in between the
        // last conversion's slot is queued again. The encoder falls behind now and then.
        let (mut queue, mut holds) = (FrameQueue::default(), VecDeque::new());
        let mut last = None;
        for n in 0..2000u64 {
            let slot = match last {
                Some(slot) if n % 7 != 0 => {
                    queue.make_room();
                    slot
                }
                _ => {
                    let (slot, _) = queue.free_slot();
                    // A new conversion: nothing may still use the slot it overwrites.
                    assert_free(slot, n, &queue, &holds);
                    last = Some(slot);
                    slot
                }
            };
            queue.frames.push_back((n, slot));
            assert!(
                queue.frames.len() + queue.taken.len() <= FRAME_TEXTURES,
                "frame {n}: the queue keeps its limit"
            );
            encode_some(&mut queue, &mut holds, n / 20 % 2 == 0);
        }
    }

    #[test]
    fn a_resized_window_is_scaled_down_to_fit_and_centred() {
        let canvas = (1280, 720);
        assert_eq!(rect(fit((1280, 720), canvas)), (0, 0, 1280, 720), "same size");
        assert_eq!(rect(fit((2560, 1440), canvas)), (0, 0, 1280, 720), "larger, same shape");
        assert_eq!(rect(fit((2560, 720), canvas)), (0, 180, 1280, 540), "wider: bands above and below");
        assert_eq!(rect(fit((1280, 1440), canvas)), (320, 0, 960, 720), "taller: bands at the sides");
        assert_eq!(
            rect(fit((640, 360), canvas)),
            (320, 180, 960, 540),
            "smaller: centred, not enlarged"
        );
        assert_eq!(
            rect(fit((1600, 500), canvas)),
            (0, 160, 1280, 560),
            "wider than the canvas only: 1280 × 400"
        );
    }

    /// A hardware encoder that starts and then fails before its first packet: the recording goes on
    /// with Windows' software encoder. Needs a GPU with a hardware H.264 encoder:
    /// `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn a_hardware_encoder_that_fails_at_once_gives_way_to_the_software_one() {
        use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
        use windows::Win32::Graphics::Direct3D11::{D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice};
        const SIZE: (u32, u32) = (640, 360);
        let _alone = crate::win::mf::tests::HARDWARE.lock().unwrap_or_else(|e| e.into_inner());
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let _media = Media::start().unwrap();
        let mut device = None;
        let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT;
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                Default::default(),
                flags,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                None,
            )
        }
        .unwrap();
        let device = device.unwrap();
        let video = VideoEncoder::new(&device, SIZE, 30, 2_000_000, true, crate::Codec::H264).unwrap();
        if !video.break_it() {
            return eprintln!("skipped, no hardware H.264 encoder");
        }
        let output = Arc::new(Mutex::new(Outputs::default()));
        let path = std::env::temp_dir().join(format!("tinycorder-test-fallback-{}.mp4", std::process::id()));
        output.lock().unwrap().start_file(path.clone());
        let inner = Arc::new(Inner {
            canvas: create_canvas(&device, SIZE, SIZE).unwrap(),
            clock: Arc::new(Clock::new()),
            started: Arc::default(),
            encoded: AtomicU64::new(0),
            lagged: AtomicU64::new(0),
            stop: AtomicBool::new(false),
            fps: 30,
            queue: Mutex::new(FrameQueue::default()),
            queued: Condvar::new(),
            output: output.clone(),
            name: Mutex::new(video.name.clone()),
        });
        let hardware = video.name.clone();
        inner.canvas.ready.store(true, Ordering::Release);
        let (video, gpu) = (Com(video), Com(device));
        thread::scope(|s| {
            s.spawn(|| encode_video(&inner, video, &gpu, 2_000_000));
            s.spawn(|| produce_frames(&inner));
            thread::sleep(Duration::from_secs(1));
            inner.stop.store(true, Ordering::Release);
        });
        assert_eq!(output.lock().unwrap().encoder_error(), None);
        let saved = output.lock().unwrap().take_file().unwrap().finish();
        let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        let _ = std::fs::remove_file(&path);
        assert_eq!(saved, Ok(path));
        assert!(size > 1000, "{size} bytes");
        let encoded = inner.encoded.load(Ordering::Relaxed);
        assert!(encoded >= 15, "only {encoded} frames of the second were encoded");
        let name = inner.name.lock().unwrap();
        assert!(
            !name.starts_with(&hardware) && name.contains(&format!("(falló {hardware}: ")),
            "{name}"
        );
    }
}
