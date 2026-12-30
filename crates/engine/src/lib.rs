use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use win::capture::{self as backend, Session};
mod hub;
pub use hub::*;
pub mod recovery;
pub use recovery::set_state_dir;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Codec {
    H264,
    Hevc,
}
pub type Waker = std::sync::Arc<dyn Fn() + Send + Sync>;
mod audio;
mod capture;
mod config;
mod fmp4;
mod media;
mod mp4;
mod win;
pub use capture::SourceId;
pub use config::{Quality, Region, Resolution};
pub use win::sys;

#[derive(Debug, Clone)]
pub struct RecordRequest {
    pub source: SourceId,
    pub region: Option<Region>,
    pub fps: u32,
    pub resolution: Resolution,
    pub quality: Quality,
    pub codec: Codec,
    pub hardware: bool,
    pub cursor: bool,
    pub separate_tracks: bool,
    pub path: PathBuf,
}

#[derive(Debug, Clone, Default)]
pub struct Status {
    pub elapsed: Duration,
    pub paused: bool,
    pub bytes: u64,
    pub frames: u64,
    pub dropped: u64,
    pub encoder: String,
    pub ended: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Finished {
    pub path: PathBuf,
    pub duration: Duration,
    pub bytes: u64,
    pub size: (u32, u32),
    pub encoder: String,
    pub dropped: u64,
    pub warning: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Capabilities {
    pub h264_hw: bool,
    pub hevc_hw: bool,
    pub encoder_name: String,
}

#[derive(Debug, Clone)]
pub struct Source {
    pub id: SourceId,
    pub name: String,
    pub detail: String, // "2560x1440 · 144 Hz", nombre del .exe
    pub size: (u32, u32),
    pub position: (i32, i32),
    pub primary: bool,
    pub stable_id: String,
}

pub fn list_sources() -> Vec<Source> {
    use windows::Win32::Graphics::Gdi::*;
    sys::init_com();
    backend::list_sources()
        .into_iter()
        .filter_map(|s| {
            let (rect, detail, stable_id, primary) = match s.id {
                SourceId::Monitor(id) => {
                    let mut m = MONITORINFOEXW::default();
                    m.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
                    unsafe { GetMonitorInfoW(HMONITOR(id as *mut _), &mut m.monitorInfo) }.ok().ok()?;
                    let mut mode = DEVMODEW {
                        dmSize: size_of::<DEVMODEW>() as u16,
                        ..Default::default()
                    };
                    let _=unsafe { EnumDisplaySettingsW(windows::core::PCWSTR(m.szDevice.as_ptr()), ENUM_CURRENT_SETTINGS, &mut mode) };
                    let hz = mode.dmDisplayFrequency;
                    let b = m.monitorInfo.rcMonitor;
                    (
                        b,
                        format!("{}×{} · {hz} Hz", b.right - b.left, b.bottom - b.top),
                        backend::display_id(id).unwrap_or_else(|| s.label.clone()),
                        m.monitorInfo.dwFlags & 1 != 0,
                    )
                }
                SourceId::Window(id) => {
                    let b = backend::frame_bounds(windows::Win32::Foundation::HWND(id as *mut _))?;
                    let exe = s.label.rsplit_once(" — ").map_or("", |(_, x)| x).to_owned();
                    (b, exe.clone(), exe, false)
                }
            };
            Some(Source {
                id: s.id,
                name: s.label,
                detail,
                stable_id,
                primary,
                size: ((rect.right - rect.left).try_into().ok()?, (rect.bottom - rect.top).try_into().ok()?),
                position: (rect.left, rect.top),
            })
        })
        .collect()
}
pub fn capabilities(source: SourceId) -> Capabilities {
    sys::init_com();
    let monitor = match source {
        SourceId::Monitor(m) => m,
        SourceId::Window(w) => sys::screen_of(w).0,
    };
    win::duplication::device_for(monitor)
        .map(|(d, _)| win::mf::probe(&d))
        .unwrap_or(Capabilities {
            h264_hw: false,
            hevc_hw: false,
            encoder_name: String::new(),
        })
}

mod record;
pub use record::Recorder;
