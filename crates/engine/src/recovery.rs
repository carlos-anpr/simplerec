use std::{
    fs,
    io::{self, Read, Write},
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
    sync::RwLock,
};

static DIR: RwLock<Option<PathBuf>> = RwLock::new(None);
pub fn set_state_dir(dir: PathBuf) {
    *DIR.write().unwrap() = Some(dir)
}

pub(crate) struct Marker(PathBuf, fs::File);
impl Marker {
    pub fn start(path: &Path) -> Result<Self, String> {
        let dir = DIR
            .read()
            .unwrap()
            .clone()
            .unwrap_or_else(|| std::env::temp_dir().join("SimpleRec"));
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        Self::create(&dir, path)
    }
    fn create(dir: &Path, path: &Path) -> Result<Self, String> {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let time = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let file = dir.join(format!("recording-{}-{time}-{id}.pending", std::process::id()));
        let mut f = fs::File::create_new(&file).map_err(|e| format!("No se pudo anotar la grabación pendiente: {e}"))?;
        let data: Vec<_> = path.as_os_str().encode_wide().flat_map(u16::to_le_bytes).collect();
        if let Err(e) = f.lock().and_then(|_| f.write_all(&data)).and_then(|_| f.sync_all()) {
            let _ = fs::remove_file(file);
            return Err(e.to_string());
        }
        Ok(Self(file, f))
    }
    pub fn clear(self) {
        drop(self.1);
        let _ = fs::remove_file(self.0);
    }
}
#[derive(Debug)]
pub struct Recovered {
    pub path: PathBuf,
    pub ok: bool,
    pub message: String,
}
pub fn recover(state_dir: &Path) -> Vec<Recovered> {
    let mut results = vec![];
    for entry in fs::read_dir(state_dir).into_iter().flatten().flatten() {
        let marker = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !name.starts_with("recording-") || !name.ends_with(".pending") {
            continue;
        }
        let Ok(mut lock) = fs::File::open(&marker) else { continue };
        if lock.try_lock().is_err() {
            continue;
        }
        // En Windows el bloqueo impide leer el marcador desde un segundo descriptor.
        let mut bytes = Vec::new();
        if Read::by_ref(&mut lock).take(65_537).read_to_end(&mut bytes).is_err() {
            continue;
        }
        if bytes.is_empty() || bytes.len() > 65_536 || !bytes.len().is_multiple_of(2) {
            let _ = fs::remove_file(marker);
            continue;
        }
        let utf16: Vec<_> = bytes.as_chunks::<2>().0.iter().map(|p| u16::from_le_bytes([p[0], p[1]])).collect();
        let path = PathBuf::from(std::ffi::OsString::from_wide(&utf16));
        if !path.is_absolute()
            || !path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("mp4"))
            || utf16.contains(&0)
        {
            let _ = fs::remove_file(marker);
            results.push(Recovered { path, ok: false, message: "El marcador no apunta a un archivo MP4 válido".into() });
            continue;
        }
        let result = crate::mp4::repair(&path);
        if matches!(&result, Err(e) if e.kind() == io::ErrorKind::WouldBlock) {
            continue;
        }
        if result.as_ref().err().is_none_or(|e| permanent(&path, e.kind())) {
            let _ = fs::remove_file(marker);
        }
        results.push(Recovered {
            path,
            ok: result.is_ok(),
            message: match result {
                Ok(true) => "Grabación recuperada".into(),
                Ok(false) => "Archivo ya cerrado".into(),
                Err(e) => format!("No se pudo recuperar el archivo: {e}"),
            },
        });
    }
    results
}

#[test]
fn un_cierre_fallido_no_bloquea_la_grabacion_siguiente() {
    let dir = std::env::temp_dir().join(format!("simplerec-marker-test-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let interrupted = dir.join("fallida.mp4");
    fs::write(&interrupted, b"fragmento incompleto").unwrap();
    let first = Marker::create(&dir, &interrupted).unwrap();
    let pending = first.0.clone();
    drop(first);
    let next = Marker::create(&dir, &dir.join("segunda.mp4")).unwrap();
    let finished = next.0.clone();
    next.clear();
    assert!(pending.exists() && !finished.exists());
    fs::remove_file(pending).unwrap();
    fs::remove_file(interrupted).unwrap();
    fs::remove_dir(dir).unwrap();
}

fn permanent(path: &Path, kind: io::ErrorKind) -> bool {
    use io::ErrorKind::*;
    match kind {
        InvalidData | UnexpectedEof | FileTooLarge => true,
        NotFound => path.parent().is_some_and(Path::is_dir),
        StorageFull => path.parent().and_then(crate::sys::free_space).is_some_and(|b| b > 256 * 1024 * 1024),
        _ => false,
    }
}

#[test]
fn rejects_other_extensions_and_retires_corrupt_files() {
    let dir = std::env::temp_dir().join(format!("simplerec-invalid-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    for file in ["not-video.txt", "broken.mp4"] {
        let path = dir.join(file);
        fs::write(&path, b"bad").unwrap();
        let marker = Marker::create(&dir, &path).unwrap();
        assert!(recover(&dir).is_empty());
        drop(marker);
        let report = recover(&dir);
        assert_eq!(report.len(), 1);
        assert!(!report[0].ok);
        assert_eq!(fs::read(&path).unwrap(), b"bad");
        assert!(recover(&dir).is_empty());
        fs::remove_file(path).unwrap();
    }
    fs::remove_dir(dir).unwrap();
}
