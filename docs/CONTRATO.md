# SimpleRec: contrato entre motor e interfaz

Grabadora de pantalla para tutoriales, solo Windows 10 2004+ / 11. Textos en español.

- `crates/engine` (`simplerec-engine`): todo lo que captura, codifica y escribe. No conoce la interfaz.
- `crates/app` (`simplerec`): interfaz en Slint, ajustes, atajos, bandeja, barra flotante.

El hilo de la interfaz NUNCA se bloquea: todo lo que pueda tardar más de ~2 ms va en otro hilo.

## API pública del motor (`simplerec_engine`)

```rust
pub type Waker = Arc<dyn Fn() + Send + Sync>;

pub enum SourceId { Monitor(isize), Window(isize) }
pub struct Source { pub id: SourceId, pub name: String, pub detail: String, // "2560x1440 · 144 Hz", nombre del .exe
                    pub size: (u32, u32), pub position: (i32, i32), pub primary: bool,
                    pub stable_id: String }        // para reencontrarla al reiniciar
pub fn list_sources() -> Vec<Source>;

pub struct Region { pub x: u32, pub y: u32, pub width: u32, pub height: u32 } // píxeles físicos del monitor
pub enum Quality { Medium, High, Max }
pub enum Resolution { Native, P2160, P1440, P1080, P720 }   // nunca amplía; dimensiones pares
pub enum Codec { H264, Hevc }
pub struct Capabilities { pub h264_hw: bool, pub hevc_hw: bool, pub encoder_name: String }
pub fn capabilities(source: SourceId) -> Capabilities;  // puede tardar: se llama en otro hilo

// Audio: vive fuera de la grabación para que los medidores funcionen antes de grabar.
pub struct AudioDevice { pub id: String, pub name: String }
pub fn list_microphones() -> Vec<AudioDevice>;
pub fn list_outputs() -> Vec<AudioDevice>;
pub struct AudioConfig { pub enabled: bool, pub device: Option<String>, pub gain: f32, pub denoise: bool }
pub struct AudioHub;   // Send + Sync; soltarlo cierra los dispositivos
impl AudioHub {
    pub fn new() -> Self;
    pub fn set_mic(&self, c: AudioConfig);        // idempotente; reabre solo si cambia el dispositivo
    pub fn set_system(&self, c: AudioConfig);
    pub fn mute_mic(&self, muted: bool);          // inmediato, también durante la grabación
    pub fn levels(&self) -> Levels;               // { mic: f32, system: f32 } pico 0..1 con caída, sin bloquear
    pub fn errors(&self) -> AudioErrors;          // { mic: Option<String>, system: Option<String> }
}

pub struct RecordRequest {
    pub source: SourceId, pub region: Option<Region>, pub fps: u32,
    pub resolution: Resolution, pub quality: Quality, pub codec: Codec, pub hardware: bool,
    pub cursor: bool, pub separate_tracks: bool, pub path: PathBuf,
}
pub struct Recorder;   // Send
impl Recorder {
    /// Vuelve cuando el primer fotograma está codificándose, o con el error. Se llama en otro hilo.
    pub fn start(r: RecordRequest, audio: &AudioHub, on_end: Waker) -> Result<Self, String>;
    pub fn set_paused(&self, paused: bool);
    pub fn status(&self) -> Status;               // barato, se llama 10-30 veces por segundo
    pub fn stop(self) -> Result<Finished, String>; // bloquea hasta que el archivo está cerrado
}
pub struct Status { pub elapsed: Duration, pub paused: bool, pub bytes: u64, pub frames: u64,
                    pub dropped: u64, pub encoder: String, pub ended: Option<String> }
// `ended`: la captura terminó sola (ventana cerrada, monitor desconectado, disco lleno…) y por qué.
pub struct Finished { pub path: PathBuf, pub duration: Duration, pub bytes: u64, pub size: (u32, u32),
                      pub encoder: String, pub dropped: u64, pub warning: Option<String> }

// Recuperación tras un corte: se anota la grabación al empezar y se borra al cerrarla bien.
pub mod recovery { pub fn recover(state_dir: &Path) -> Vec<Recovered>; /* { path, ok, message } */ }
pub fn set_state_dir(dir: PathBuf);

pub mod sys {
    pub fn exclude_from_capture(hwnd: isize, exclude: bool) -> bool;   // dice si se logró
    pub fn free_space(dir: &Path) -> Option<u64>;
    pub fn open_file(p: &Path); pub fn show_in_folder(p: &Path);
    pub fn single_instance(name: &str, on_second: Waker) -> bool;      // false: ya hay otra y se la ha avisado
    pub struct RegionBorder; // marco alrededor del área grabada, excluido de la captura; Drop lo quita
}
```
