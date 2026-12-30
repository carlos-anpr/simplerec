use super::*;
use std::path::Path;
use std::sync::mpsc;
use std::thread;

pub struct Recorder {
    shared: Arc<backend::Shared>,
    ended: Arc<Mutex<Option<String>>>,
    final_status: Arc<Mutex<Option<Status>>>,
    /// Lo último que se supo, para no esperar nunca a un disco que no contesta.
    last: Mutex<Status>,
    stop: mpsc::Sender<()>,
    worker: thread::JoinHandle<Result<Finished, String>>,
}

impl Recorder {
    pub fn start(mut r: RecordRequest, audio: &AudioHub, on_end: Waker) -> Result<Self, String> {
        if !(1..=240).contains(&r.fps) {
            return Err("Frecuencia de vídeo fuera de rango".into());
        }
        r.path = std::path::absolute(r.path).map_err(|e| e.to_string())?;
        if r.path.exists() {
            return Err("Ya existe el archivo de destino".into());
        }
        if r.codec == Codec::Hevc && (!r.hardware || !capabilities(r.source).hevc_hw) {
            return Err("HEVC requiere hardware compatible".into());
        }
        let inputs = audio.inputs();
        let (ready, rx) = mpsc::sync_channel(1);
        let (stop, commands) = mpsc::channel();
        let ended = Arc::new(Mutex::new(None));
        let reason = ended.clone();
        let final_status = Arc::new(Mutex::new(None));
        let final_snap = final_status.clone();
        let worker = thread::Builder::new()
            .name("grabación".into())
            .spawn(move || {
                sys::init_com();
                let marker = recovery::Marker::start(&r.path)?;
                let tracks = audio_tracks(inputs.len(), r.separate_tracks);
                let opts = capture::SessionOptions {
                    source: r.source,
                    fps: r.fps,
                    cursor: r.cursor,
                    record: Some(capture::RecordConfig {
                        hardware: r.hardware,
                        codec: r.codec,
                        quality: r.quality,
                        resolution: r.resolution,
                        audio_tracks: tracks,
                        region: r.region,
                    }),
                };
                let session = match Session::start(opts, None) {
                    Ok(s) => s,
                    Err(e) => {
                        marker.clear();
                        return Err(e);
                    }
                };
                let shared = session.shared.clone();
                shared.outputs.lock().unwrap().start_file(r.path.clone());
                let mixer = (!inputs.is_empty()).then(|| hub::Mix::start(inputs, tracks > 1, shared.clone()));
                let start = Instant::now();
                let mut started = false;
                let mut last_check = Instant::now();
                let mut disk = DiskMeter::new(r.path.parent().map(Path::to_path_buf));
                let mut loop_reason: Option<String> = None;
                loop {
                    if commands.recv_timeout(Duration::from_millis(25)) != Err(mpsc::RecvTimeoutError::Timeout) {
                        break;
                    }
                    let failure = {
                        let out = shared.outputs.lock().unwrap();
                        if out.failed() {
                            Some(
                                out.encoder_error()
                                    .or_else(|| out.error())
                                    .unwrap_or("No se pudo escribir el archivo")
                                    .to_owned(),
                            )
                        } else if session.is_finished() {
                            Some(SOURCE_LOST.into())
                        } else if !started && start.elapsed() > Duration::from_secs(15) {
                            Some("Tiempo agotado esperando el primer fotograma".into())
                        } else {
                            if !started && out.file_bytes() > 0 {
                                started = true;
                                let _ = ready.send(shared.clone());
                            }
                            None
                        }
                    };
                    let failure = failure.or_else(|| {
                        if last_check.elapsed() < Duration::from_secs(1) {
                            return None;
                        }
                        last_check = Instant::now();
                        let connected = match r.source {
                            SourceId::Monitor(m) => backend::display_connected(m),
                            SourceId::Window(w) => backend::window_open(w),
                        };
                        if !connected {
                            return Some("Se desconectó el monitor o se cerró la ventana".into());
                        }
                        if disk.poll().is_some_and(|b| b < 16 * 1024 * 1024) {
                            return Some("Espacio en disco insuficiente".into());
                        }
                        None
                    });
                    if let Some(e) = failure {
                        loop_reason = Some(e);
                        break;
                    }
                }
                shared.clock.stop();
                drop(mixer);
                let mut snap = status(&shared, &reason, &final_snap);
                let size = shared.sizes.lock().unwrap().map(|(_, size)| size).unwrap_or_default();
                let (mut encoder, err) = session.stop();
                let resolved = resolve_end_reason(loop_reason, err);
                if let Some(video) = encoder.as_mut() {
                    video.drain();
                    snap.encoder = video.name();
                    (snap.frames, snap.dropped) = video.stats();
                }
                snap.ended = resolved.clone();
                let (file, recorded, paused, written) = {
                    let mut out = shared.outputs.lock().unwrap();
                    let paused = out.file_paused();
                    let written = out.file_bytes();
                    let file = out.take_file();
                    let recorded = out.recorded();
                    (file, recorded, paused, written)
                };
                snap.elapsed = recorded;
                snap.paused = paused;
                snap.bytes = written;
                *final_snap.lock().unwrap() = Some(snap.clone());
                if let Some(e) = resolved.clone() {
                    *reason.lock().unwrap() = Some(e);
                    if started {
                        on_end();
                    }
                }
                let warning = resolved;
                drop(encoder);
                let result = file
                    .ok_or_else(|| "No se pudo iniciar el vídeo".to_string())
                    .and_then(|f| f.finish());
                if result.is_ok() || !r.path.exists() {
                    marker.clear();
                }
                let path = result.map_err(|e| final_error(e, warning.clone()))?;
                let bytes = path.metadata().map_err(|e| e.to_string())?.len();
                snap.bytes = bytes;
                *final_snap.lock().unwrap() = Some(snap.clone());
                Ok(Finished {
                    path,
                    duration: snap.elapsed,
                    bytes,
                    size,
                    encoder: snap.encoder,
                    dropped: snap.dropped,
                    warning,
                })
            })
            .map_err(|e| e.to_string())?;

        match rx.recv() {
            Ok(shared) => Ok(Self {
                shared,
                ended,
                final_status,
                last: Mutex::default(),
                stop,
                worker,
            }),
            Err(_) => Err(join(worker).err().unwrap_or_else(|| "La captura terminó al iniciarse".into())),
        }
    }
    /// Sin esperar a un disco que no contesta: entonces se aplica en cuanto se pueda, con la hora de ahora.
    pub fn set_paused(&self, paused: bool) {
        let at = self.shared.clock.elapsed();
        for _ in 0..25 {
            if let Ok(mut out) = self.shared.outputs.try_lock() {
                out.set_file_paused(paused, at);
                return;
            }
            thread::sleep(Duration::from_millis(2));
        }
        let shared = self.shared.clone();
        thread::spawn(move || shared.outputs.lock().unwrap().set_file_paused(paused, at));
    }
    pub fn status(&self) -> Status {
        let mut last = self.last.lock().unwrap();
        if let Some(now) = try_status(&self.shared, &self.ended, &self.final_status) {
            *last = now;
        }
        last.clone()
    }
    pub fn stop(self) -> Result<Finished, String> {
        self.shared.clock.stop();
        let _ = self.stop.send(());
        join(self.worker)
    }
}
fn join(worker: thread::JoinHandle<Result<Finished, String>>) -> Result<Finished, String> {
    worker.join().map_err(|_| "Falló el hilo de grabación".to_owned())?
}
fn status(shared: &backend::Shared, ended: &Mutex<Option<String>>, final_status: &Mutex<Option<Status>>) -> Status {
    if let Some(snap) = final_status.lock().unwrap().clone() {
        return snap;
    }
    let encoder = encoder_status(shared.encoder.lock().unwrap().as_ref());
    file_status(&shared.outputs.lock().unwrap(), encoder, ended)
}

/// Sin esperar: `outputs` está bloqueado mientras se escribe el archivo, y un disco de red puede no volver.
fn try_status(
    shared: &backend::Shared,
    ended: &Mutex<Option<String>>,
    final_status: &Mutex<Option<Status>>,
) -> Option<Status> {
    if let Some(snap) = final_status.lock().unwrap().clone() {
        return Some(snap);
    }
    let encoder = encoder_status(shared.encoder.try_lock().ok()?.as_ref());
    let out = shared.outputs.try_lock().ok()?;
    Some(file_status(&out, encoder, ended))
}

fn encoder_status(encoder: Option<&win::encoder::Encoder>) -> (u64, u64, String) {
    encoder
        .map(|e| {
            let (frames, dropped) = e.stats();
            (frames, dropped, e.name())
        })
        .unwrap_or_default()
}

fn file_status(
    out: &win::encoder::Outputs,
    (frames, dropped, encoder): (u64, u64, String),
    ended: &Mutex<Option<String>>,
) -> Status {
    Status {
        elapsed: out.recorded(),
        paused: out.file_paused(),
        bytes: out.file_bytes(),
        frames,
        dropped,
        encoder,
        ended: ended.lock().unwrap().clone(),
    }
}

fn audio_tracks(inputs: usize, separate_tracks: bool) -> usize {
    match inputs {
        0 => 0,
        1 => 1,
        n if separate_tracks => n + 1,
        _ => 1,
    }
}

const SOURCE_LOST: &str = "Se perdió la fuente de vídeo";

fn resolve_end_reason(loop_reason: Option<String>, session_err: Option<String>) -> Option<String> {
    match (loop_reason, session_err) {
        (Some(r), Some(err)) if r == SOURCE_LOST => Some(err),
        (Some(r), _) => Some(r),
        (None, err) => err,
    }
}

fn final_error(file_err: String, warning: Option<String>) -> String {
    if file_err == "no se codificó ningún fotograma" || file_err == "No se pudo iniciar el vídeo" {
        warning.unwrap_or(file_err)
    } else {
        file_err
    }
}

/// Consulta el espacio libre en un hilo aparte para que una carpeta de red colgada
/// nunca bloquee el bucle de grabación ni la parada.
struct DiskMeter {
    ask: Option<mpsc::SyncSender<()>>,
    reply: mpsc::Receiver<Option<u64>>,
    waiting: bool,
    last: Option<u64>,
}

impl DiskMeter {
    fn new(dir: Option<PathBuf>) -> Self {
        Self::with_probe(move || dir.as_deref().and_then(sys::free_space))
    }

    fn with_probe(probe: impl Fn() -> Option<u64> + Send + 'static) -> Self {
        let (ask_tx, ask_rx) = mpsc::sync_channel::<()>(1);
        let (reply_tx, reply_rx) = mpsc::channel();
        let ask = thread::Builder::new()
            .name("espacio-disco".into())
            .spawn(move || {
                while ask_rx.recv().is_ok() {
                    if reply_tx.send(probe()).is_err() {
                        break;
                    }
                }
            })
            .ok()
            .map(|_| ask_tx);
        Self {
            ask,
            reply: reply_rx,
            waiting: false,
            last: None,
        }
    }

    fn poll(&mut self) -> Option<u64> {
        while let Ok(bytes) = self.reply.try_recv() {
            self.waiting = false;
            self.last = bytes;
        }
        if !self.waiting
            && let Some(ask) = &self.ask
            && ask.try_send(()).is_ok()
        {
            self.waiting = true;
        }
        self.last
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pistas_de_audio_colapsa_una_sola_entrada() {
        assert_eq!(audio_tracks(0, false), 0);
        assert_eq!(audio_tracks(0, true), 0);
        assert_eq!(audio_tracks(1, false), 1);
        assert_eq!(audio_tracks(1, true), 1);
        assert_eq!(audio_tracks(2, false), 1);
        assert_eq!(audio_tracks(2, true), 3);
    }

    #[test]
    fn medidor_de_disco_no_bloquea_con_carpeta_colgada() {
        let (unlock_tx, unlock_rx) = mpsc::channel::<()>();
        let mut hung = DiskMeter::with_probe(move || {
            let _ = unlock_rx.recv();
            Some(0)
        });
        let t0 = Instant::now();
        assert_eq!(hung.poll(), None);
        assert_eq!(hung.poll(), None);
        drop(hung);
        assert!(t0.elapsed() < Duration::from_millis(100));
        let _ = unlock_tx.send(());

        let mut fast = DiskMeter::with_probe(|| Some(8 * 1024 * 1024));
        let deadline = Instant::now() + Duration::from_secs(1);
        while fast.poll().is_none() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(fast.poll(), Some(8 * 1024 * 1024));
    }

    #[test]
    fn error_final_conserva_el_detalle_y_la_ruta_del_archivo() {
        let detallado = "Disco lleno (lo grabado hasta entonces está en 'C:\\Videos\\a.mp4')".to_string();
        assert_eq!(
            final_error(detallado.clone(), Some("No se pudo escribir el archivo".into())),
            detallado
        );
        assert_eq!(
            final_error(
                "no se codificó ningún fotograma".into(),
                Some("Tiempo agotado esperando el primer fotograma".into())
            ),
            "Tiempo agotado esperando el primer fotograma"
        );
        assert_eq!(
            final_error("no se codificó ningún fotograma".into(), None),
            "no se codificó ningún fotograma"
        );
    }

    #[test]
    fn motivo_de_cierre_prefiere_el_error_real_de_la_sesion() {
        assert_eq!(
            resolve_end_reason(Some(SOURCE_LOST.into()), Some("DXGI_ERROR_DEVICE_RESET".into())),
            Some("DXGI_ERROR_DEVICE_RESET".into())
        );
        assert_eq!(
            resolve_end_reason(Some(SOURCE_LOST.into()), None),
            Some(SOURCE_LOST.into())
        );
        assert_eq!(
            resolve_end_reason(Some("Espacio en disco insuficiente".into()), Some("otro".into())),
            Some("Espacio en disco insuficiente".into())
        );
        assert_eq!(
            resolve_end_reason(None, Some("fallo al cerrar".into())),
            Some("fallo al cerrar".into())
        );
    }

    #[test]
    fn estado_final_conserva_la_instantanea_completa() {
        let shared = backend::Shared::new_for_test();
        let ended = Mutex::new(Some("Ventana cerrada".into()));
        let saved = Status {
            elapsed: Duration::from_millis(4320),
            paused: true,
            bytes: 1_234_567,
            frames: 130,
            dropped: 2,
            encoder: "NVIDIA H.264".into(),
            ended: Some("Ventana cerrada".into()),
        };
        let final_status = Mutex::new(Some(saved.clone()));
        let got = status(&shared, &ended, &final_status);
        assert_eq!(got.elapsed, saved.elapsed);
        assert_eq!(got.paused, saved.paused);
        assert_eq!(got.bytes, saved.bytes);
        assert_eq!(got.frames, saved.frames);
        assert_eq!(got.dropped, saved.dropped);
        assert_eq!(got.encoder, saved.encoder);
        assert_eq!(got.ended, saved.ended);
    }

    #[test]
    fn consultar_el_estado_no_espera_a_un_disco_colgado() {
        let shared = backend::Shared::new_for_test();
        let (ended, final_status) = (Mutex::new(None), Mutex::new(None));
        assert!(try_status(&shared, &ended, &final_status).is_some());
        let _escribiendo = shared.outputs.lock().unwrap();
        assert!(try_status(&shared, &ended, &final_status).is_none());
    }
}
