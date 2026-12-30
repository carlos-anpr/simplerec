use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const ARCHIVO: &str = "ajustes.json";
const ARCHIVO_ROTO: &str = "ajustes.json.roto";
const ESPERA_AGRUPADO: Duration = Duration::from_millis(400);
const REINTENTOS_RENOMBRE: u32 = 20;
const ESPERA_REINTENTO: Duration = Duration::from_millis(15);

/// Zona rectangular elegida dentro de una pantalla, en píxeles físicos.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Area {
    pub pantalla: String,
    pub x: u32,
    pub y: u32,
    pub ancho: u32,
    pub alto: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Atajos {
    pub grabar: Option<String>,
    pub pausar: Option<String>,
    pub finalizar: Option<String>,
    pub barra: Option<String>,
    pub silenciar: Option<String>,
}

impl Default for Atajos {
    fn default() -> Self {
        Self {
            grabar: Some("Ctrl+Alt+R".to_string()),
            pausar: Some("Ctrl+Alt+P".to_string()),
            finalizar: Some("Ctrl+Alt+S".to_string()),
            barra: Some("Ctrl+Alt+H".to_string()),
            silenciar: Some("Ctrl+Alt+M".to_string()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Ajustes {
    pub resolucion: u32,
    pub fps: u32,
    pub calidad: u32,
    pub codec: u32,
    pub hardware: bool,
    pub cursor: bool,
    pub cuenta_atras: u32,
    pub mic: bool,
    pub sistema: bool,
    pub volumen_mic: f32,
    pub volumen_sistema: f32,
    pub reducir_ruido: bool,
    pub pistas_separadas: bool,
    pub microfono: Option<String>,
    pub salida: Option<String>,
    pub carpeta: PathBuf,
    pub tema: u32,
    pub mostrar_barra: bool,
    pub tipo_fuente: u32,
    pub pantalla: Option<String>,
    pub area: Option<Area>,
    pub posicion_ventana: Option<(i32, i32)>,
    pub posicion_barra: Option<(i32, i32)>,
    pub atajos: Atajos,
}

impl Default for Ajustes {
    fn default() -> Self {
        Self {
            resolucion: 0,
            fps: 30,
            calidad: 1,
            codec: 0,
            hardware: true,
            cursor: true,
            cuenta_atras: 3,
            mic: true,
            sistema: true,
            volumen_mic: 1.0,
            volumen_sistema: 1.0,
            reducir_ruido: false,
            pistas_separadas: false,
            microfono: None,
            salida: None,
            carpeta: carpeta_por_defecto(),
            tema: 0,
            mostrar_barra: true,
            tipo_fuente: 0,
            pantalla: None,
            area: None,
            posicion_ventana: None,
            posicion_barra: None,
            atajos: Atajos::default(),
        }
    }
}

fn carpeta_por_defecto() -> PathBuf {
    let base = dirs::video_dir()
        .or_else(|| dirs::home_dir().map(|casa| casa.join("Videos")))
        .unwrap_or_else(|| PathBuf::from("Videos"));
    base.join("SimpleRec")
}

impl Ajustes {
    /// Lee `ajustes.json` de `dir`. Un archivo ilegible o dañado nunca impide arrancar.
    pub fn cargar(dir: &Path) -> (Ajustes, Option<String>) {
        let ruta = dir.join(ARCHIVO);
        let texto = match fs::read_to_string(&ruta) {
            Ok(texto) => texto,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return (Ajustes::default(), None),
            Err(e) => {
                return (
                    Ajustes::default(),
                    Some(format!("No se pudo leer la configuración: {e}")),
                );
            }
        };
        // Un BOM de UTF-8 no es JSON válido pero lo escriben algunos editores.
        let texto = texto.strip_prefix('\u{feff}').unwrap_or(&texto);
        let valor: Value = match serde_json::from_str(texto) {
            Ok(valor) => valor,
            Err(_) => return apartar_corrupto(dir, &ruta),
        };
        let Some(objeto) = valor.as_object() else {
            return apartar_corrupto(dir, &ruta);
        };
        (leer_objeto(objeto), None)
    }

    /// Escribe `ajustes.json` de forma atómica: primero un temporal y luego rename.
    pub fn guardar(&self, dir: &Path) -> Result<(), String> {
        fs::create_dir_all(dir)
            .map_err(|e| format!("No se pudo crear la carpeta de ajustes: {e}"))?;
        let mut datos = serde_json::to_vec_pretty(self)
            .map_err(|e| format!("No se pudieron preparar los ajustes: {e}"))?;
        datos.push(b'\n');

        static CONTADOR: AtomicU64 = AtomicU64::new(0);
        let n = CONTADOR.fetch_add(1, Ordering::Relaxed);
        let temporal = dir.join(format!("{ARCHIVO}.{}.{}.tmp", std::process::id(), n));
        let destino = dir.join(ARCHIVO);

        let escritura = (|| -> Result<(), String> {
            let mut archivo = fs::File::create(&temporal)
                .map_err(|e| format!("No se pudo crear el archivo temporal de ajustes: {e}"))?;
            archivo
                .write_all(&datos)
                .map_err(|e| format!("No se pudieron escribir los ajustes: {e}"))?;
            archivo
                .sync_all()
                .map_err(|e| format!("No se pudieron guardar los ajustes en disco: {e}"))?;
            Ok(())
        })();
        if let Err(e) = escritura {
            let _ = fs::remove_file(&temporal);
            return Err(e);
        }

        match renombrar_reintentando(&temporal, &destino) {
            Ok(()) => Ok(()),
            Err(e) => {
                let _ = fs::remove_file(&temporal);
                Err(format!("No se pudieron guardar los ajustes: {e}"))
            }
        }
    }
}

fn apartar_corrupto(dir: &Path, ruta: &Path) -> (Ajustes, Option<String>) {
    let roto = dir.join(ARCHIVO_ROTO);
    let aviso = match renombrar_reintentando(ruta, &roto) {
        Ok(()) => "La configuración estaba dañada; se han restaurado los ajustes predeterminados."
            .to_string(),
        Err(e) => format!(
            "La configuración estaba dañada y no se pudo apartar ({e}); se han restaurado los ajustes predeterminados."
        ),
    };
    (Ajustes::default(), Some(aviso))
}

fn renombrar_reintentando(origen: &Path, destino: &Path) -> io::Result<()> {
    let mut intento = 0;
    loop {
        match fs::rename(origen, destino) {
            Ok(()) => return Ok(()),
            Err(e) => {
                intento += 1;
                // En Windows otro proceso (antivirus, lector) puede tener el archivo abierto un instante.
                if intento >= REINTENTOS_RENOMBRE {
                    return Err(e);
                }
                thread::sleep(ESPERA_REINTENTO);
            }
        }
    }
}

fn leer_objeto(objeto: &Map<String, Value>) -> Ajustes {
    let mut ajustes = Ajustes::default();
    ajustes.resolucion = entero(objeto, "resolucion", ajustes.resolucion, |n| n <= 3);
    ajustes.fps = entero(objeto, "fps", ajustes.fps, |n| matches!(n, 30 | 60));
    ajustes.calidad = entero(objeto, "calidad", ajustes.calidad, |n| n <= 2);
    ajustes.codec = entero(objeto, "codec", ajustes.codec, |n| n <= 1);
    ajustes.hardware = booleano(objeto, "hardware", ajustes.hardware);
    ajustes.cursor = booleano(objeto, "cursor", ajustes.cursor);
    ajustes.cuenta_atras = entero(objeto, "cuenta_atras", ajustes.cuenta_atras, |n| {
        matches!(n, 0 | 3 | 5)
    });
    ajustes.mic = booleano(objeto, "mic", ajustes.mic);
    ajustes.sistema = booleano(objeto, "sistema", ajustes.sistema);
    ajustes.volumen_mic = volumen(objeto, "volumen_mic", ajustes.volumen_mic);
    ajustes.volumen_sistema = volumen(objeto, "volumen_sistema", ajustes.volumen_sistema);
    ajustes.reducir_ruido = booleano(objeto, "reducir_ruido", ajustes.reducir_ruido);
    ajustes.pistas_separadas = booleano(objeto, "pistas_separadas", ajustes.pistas_separadas);
    ajustes.microfono = texto_opcional(objeto, "microfono");
    ajustes.salida = texto_opcional(objeto, "salida");
    ajustes.carpeta = match objeto.get("carpeta").and_then(Value::as_str) {
        Some(carpeta) if !carpeta.trim().is_empty() => PathBuf::from(carpeta),
        _ => carpeta_por_defecto(),
    };
    ajustes.tema = entero(objeto, "tema", ajustes.tema, |n| n <= 2);
    ajustes.mostrar_barra = booleano(objeto, "mostrar_barra", ajustes.mostrar_barra);
    ajustes.tipo_fuente = entero(objeto, "tipo_fuente", ajustes.tipo_fuente, |n| n <= 2);
    ajustes.pantalla = texto_opcional(objeto, "pantalla");
    ajustes.area = objeto.get("area").and_then(leer_area);
    ajustes.posicion_ventana = objeto.get("posicion_ventana").and_then(leer_par);
    ajustes.posicion_barra = objeto.get("posicion_barra").and_then(leer_par);
    if let Some(atajos) = objeto.get("atajos").and_then(Value::as_object) {
        ajustes.atajos = leer_atajos(atajos);
    }
    ajustes
}

fn entero(
    objeto: &Map<String, Value>,
    clave: &str,
    defecto: u32,
    valido: impl Fn(u32) -> bool,
) -> u32 {
    match objeto.get(clave).and_then(Value::as_u64) {
        Some(n) if n <= u64::from(u32::MAX) && valido(n as u32) => n as u32,
        _ => defecto,
    }
}

fn booleano(objeto: &Map<String, Value>, clave: &str, defecto: bool) -> bool {
    objeto
        .get(clave)
        .and_then(Value::as_bool)
        .unwrap_or(defecto)
}

fn volumen(objeto: &Map<String, Value>, clave: &str, defecto: f32) -> f32 {
    objeto
        .get(clave)
        .and_then(Value::as_f64)
        .map(|v| v as f32)
        .filter(|v| v.is_finite() && (0.0..=2.0).contains(v))
        .unwrap_or(defecto)
}

fn texto_opcional(objeto: &Map<String, Value>, clave: &str) -> Option<String> {
    objeto
        .get(clave)
        .and_then(Value::as_str)
        .map(str::to_string)
}

fn leer_area(valor: &Value) -> Option<Area> {
    let objeto = valor.as_object()?;
    let pantalla = objeto.get("pantalla")?.as_str()?.to_string();
    let x = u32::try_from(objeto.get("x")?.as_u64()?).ok()?;
    let y = u32::try_from(objeto.get("y")?.as_u64()?).ok()?;
    let ancho = u32::try_from(objeto.get("ancho")?.as_u64()?).ok()?;
    let alto = u32::try_from(objeto.get("alto")?.as_u64()?).ok()?;
    if ancho == 0 || alto == 0 {
        return None;
    }
    Some(Area {
        pantalla,
        x,
        y,
        ancho,
        alto,
    })
}

fn leer_par(valor: &Value) -> Option<(i32, i32)> {
    let lista = valor.as_array()?;
    if lista.len() != 2 {
        return None;
    }
    let x = i32::try_from(lista[0].as_i64()?).ok()?;
    let y = i32::try_from(lista[1].as_i64()?).ok()?;
    Some((x, y))
}

fn leer_atajos(objeto: &Map<String, Value>) -> Atajos {
    let defecto = Atajos::default();
    Atajos {
        grabar: leer_atajo(objeto, "grabar", &defecto.grabar),
        pausar: leer_atajo(objeto, "pausar", &defecto.pausar),
        finalizar: leer_atajo(objeto, "finalizar", &defecto.finalizar),
        barra: leer_atajo(objeto, "barra", &defecto.barra),
        silenciar: leer_atajo(objeto, "silenciar", &defecto.silenciar),
    }
}

fn leer_atajo(
    objeto: &Map<String, Value>,
    clave: &str,
    defecto: &Option<String>,
) -> Option<String> {
    match objeto.get(clave) {
        Some(Value::String(texto)) => Some(texto.clone()),
        Some(Value::Null) => None,
        _ => defecto.clone(),
    }
}

/// Guarda ajustes en segundo plano, agrupando los cambios seguidos durante 400 ms.
pub struct Guardador {
    emisor: Option<Sender<Ajustes>>,
    hilo: Option<JoinHandle<()>>,
    ultimo_error: Arc<Mutex<Option<String>>>,
}

impl Guardador {
    pub fn nuevo(dir: impl Into<PathBuf>) -> Self {
        let dir = dir.into();
        let (emisor, receptor) = mpsc::channel();
        let ultimo_error = Arc::new(Mutex::new(None));
        let error_hilo = Arc::clone(&ultimo_error);
        let hilo = thread::Builder::new()
            .name("guardado-ajustes".to_string())
            .spawn(move || bucle_guardado(receptor, dir, error_hilo));
        match hilo {
            Ok(hilo) => Self {
                emisor: Some(emisor),
                hilo: Some(hilo),
                ultimo_error,
            },
            Err(e) => {
                if let Ok(mut error) = ultimo_error.lock() {
                    *error = Some(format!(
                        "No se pudo iniciar el guardado en segundo plano: {e}"
                    ));
                }
                Self {
                    emisor: None,
                    hilo: None,
                    ultimo_error,
                }
            }
        }
    }

    /// Encola una instantánea de los ajustes; los cambios muy seguidos se agrupan.
    pub fn guardar(&self, ajustes: Ajustes) {
        if let Some(emisor) = &self.emisor {
            let _ = emisor.send(ajustes);
        }
    }

    /// Escribe lo que quede pendiente y espera al hilo de guardado.
    pub fn cerrar(&mut self) {
        self.terminar();
    }

    pub fn ultimo_error(&self) -> Option<String> {
        self.ultimo_error
            .lock()
            .ok()
            .and_then(|error| error.clone())
    }

    fn terminar(&mut self) {
        self.emisor = None;
        if let Some(hilo) = self.hilo.take() {
            let _ = hilo.join();
        }
    }
}

impl Drop for Guardador {
    fn drop(&mut self) {
        self.terminar();
    }
}

fn bucle_guardado(
    receptor: Receiver<Ajustes>,
    dir: PathBuf,
    ultimo_error: Arc<Mutex<Option<String>>>,
) {
    let mut pendiente: Option<Ajustes> = None;
    let mut plazo = Instant::now();
    loop {
        if pendiente.is_some() {
            let espera = plazo.saturating_duration_since(Instant::now());
            match receptor.recv_timeout(espera) {
                Ok(ajustes) => {
                    pendiente = Some(ajustes);
                    plazo = Instant::now() + ESPERA_AGRUPADO;
                }
                Err(RecvTimeoutError::Timeout) => {
                    escribir_pendiente(&mut pendiente, &dir, &ultimo_error);
                }
                Err(RecvTimeoutError::Disconnected) => {
                    escribir_pendiente(&mut pendiente, &dir, &ultimo_error);
                    break;
                }
            }
        } else {
            match receptor.recv() {
                Ok(ajustes) => {
                    pendiente = Some(ajustes);
                    plazo = Instant::now() + ESPERA_AGRUPADO;
                }
                Err(_) => break,
            }
        }
    }
}

fn escribir_pendiente(
    pendiente: &mut Option<Ajustes>,
    dir: &Path,
    ultimo_error: &Arc<Mutex<Option<String>>>,
) {
    if let Some(ajustes) = pendiente.take() {
        let resultado = ajustes.guardar(dir);
        if let Ok(mut error) = ultimo_error.lock() {
            *error = resultado.err();
        }
    }
}

#[cfg(test)]
mod pruebas {
    use super::*;
    use serde_json::json;

    struct DirTemporal(PathBuf);

    impl DirTemporal {
        fn nuevo(nombre: &str) -> Self {
            static CONTADOR: AtomicU64 = AtomicU64::new(0);
            let ruta = std::env::temp_dir().join(format!(
                "simplerec-ajustes-{nombre}-{}-{}",
                std::process::id(),
                CONTADOR.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&ruta);
            fs::create_dir_all(&ruta).expect("crear carpeta temporal");
            Self(ruta)
        }

        fn ruta(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for DirTemporal {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn los_valores_por_defecto_son_los_del_contrato() {
        let a = Ajustes::default();
        assert_eq!(a.resolucion, 0);
        assert_eq!(a.fps, 30);
        assert_eq!(a.calidad, 1);
        assert_eq!(a.codec, 0);
        assert!(a.hardware);
        assert!(a.cursor);
        assert_eq!(a.cuenta_atras, 3);
        assert!(a.mic);
        assert!(a.sistema);
        assert_eq!(a.volumen_mic, 1.0);
        assert_eq!(a.volumen_sistema, 1.0);
        assert!(!a.reducir_ruido);
        assert!(!a.pistas_separadas);
        assert_eq!(a.microfono, None);
        assert_eq!(a.salida, None);
        assert_eq!(
            a.carpeta.file_name(),
            Some(std::ffi::OsStr::new("SimpleRec"))
        );
        assert_eq!(a.tema, 0);
        assert!(a.mostrar_barra);
        assert_eq!(a.tipo_fuente, 0);
        assert_eq!(a.pantalla, None);
        assert_eq!(a.area, None);
        assert_eq!(a.posicion_ventana, None);
        assert_eq!(a.posicion_barra, None);
        assert_eq!(a.atajos.grabar.as_deref(), Some("Ctrl+Alt+R"));
        assert_eq!(a.atajos.pausar.as_deref(), Some("Ctrl+Alt+P"));
        assert_eq!(a.atajos.finalizar.as_deref(), Some("Ctrl+Alt+S"));
        assert_eq!(a.atajos.barra.as_deref(), Some("Ctrl+Alt+H"));
        assert_eq!(a.atajos.silenciar.as_deref(), Some("Ctrl+Alt+M"));
    }

    #[test]
    fn serde_rellena_campos_que_faltan_con_el_default() {
        let leidos: Ajustes =
            serde_json::from_value(json!({"fps": 60, "tema": 2})).expect("deserializar");
        assert_eq!(leidos.fps, 60);
        assert_eq!(leidos.tema, 2);
        assert_eq!(leidos.calidad, 1);
        assert_eq!(leidos.atajos, Atajos::default());
    }

    #[test]
    fn sin_archivo_devuelve_los_valores_por_defecto_sin_aviso() {
        let dir = DirTemporal::nuevo("falta");
        let (ajustes, aviso) = Ajustes::cargar(dir.ruta());
        assert_eq!(ajustes, Ajustes::default());
        assert_eq!(aviso, None);
    }

    #[test]
    fn guardar_y_cargar_conserva_todo() {
        let dir = DirTemporal::nuevo("ida-vuelta");
        let original = Ajustes {
            resolucion: 3,
            fps: 60,
            calidad: 2,
            codec: 1,
            hardware: false,
            cursor: false,
            cuenta_atras: 5,
            mic: false,
            sistema: false,
            volumen_mic: 0.7,
            volumen_sistema: 1.35,
            reducir_ruido: true,
            pistas_separadas: true,
            microfono: Some("mic-123".to_string()),
            salida: Some("altavoces-456".to_string()),
            carpeta: dir.ruta().join("Mis grabaciones"),
            tema: 2,
            mostrar_barra: false,
            tipo_fuente: 2,
            pantalla: Some("pantalla-estable".to_string()),
            area: Some(Area {
                pantalla: "pantalla-estable".to_string(),
                x: 10,
                y: 20,
                ancho: 1280,
                alto: 720,
            }),
            posicion_ventana: Some((-100, 50)),
            posicion_barra: Some((1920, 1040)),
            atajos: Atajos {
                grabar: Some("Ctrl+Alt+F9".to_string()),
                pausar: None,
                finalizar: Some("Ctrl+Alt+S".to_string()),
                barra: None,
                silenciar: Some("Ctrl+Alt+M".to_string()),
            },
        };

        original.guardar(dir.ruta()).expect("guardar");
        let (leidos, aviso) = Ajustes::cargar(dir.ruta());
        assert_eq!(aviso, None);
        assert_eq!(leidos, original);
    }

    #[test]
    fn archivo_corrupto_se_aparta_y_se_avisa() {
        let dir = DirTemporal::nuevo("corrupto");
        let ruta = dir.ruta().join(ARCHIVO);
        fs::write(&ruta, b"{ esto no es json").expect("escribir");

        let (ajustes, aviso) = Ajustes::cargar(dir.ruta());
        assert_eq!(ajustes, Ajustes::default());
        assert!(aviso.is_some());
        assert!(!ruta.exists());
        assert_eq!(
            fs::read(dir.ruta().join(ARCHIVO_ROTO)).expect("roto"),
            b"{ esto no es json"
        );
    }

    #[test]
    fn un_json_que_no_es_objeto_tambien_se_aparta() {
        let dir = DirTemporal::nuevo("no-objeto");
        let ruta = dir.ruta().join(ARCHIVO);
        fs::write(&ruta, b"[1, 2, 3]").expect("escribir");

        let (ajustes, aviso) = Ajustes::cargar(dir.ruta());
        assert_eq!(ajustes, Ajustes::default());
        assert!(aviso.is_some());
        assert!(dir.ruta().join(ARCHIVO_ROTO).exists());
    }

    #[test]
    fn valores_fuera_de_rango_se_corregian_sin_perder_el_resto() {
        let dir = DirTemporal::nuevo("rangos");
        let ruta = dir.ruta().join(ARCHIVO);
        fs::write(
            &ruta,
            json!({
                "resolucion": 9,
                "fps": 120,
                "calidad": 7,
                "codec": 4,
                "cuenta_atras": 4,
                "volumen_mic": 5.0,
                "volumen_sistema": -0.5,
                "tema": 2,
                "tipo_fuente": 8,
                "mic": false,
                "pantalla": "mi-pantalla",
                "area": { "pantalla": "mi-pantalla", "x": 0, "y": 0, "ancho": 0, "alto": 720 }
            })
            .to_string(),
        )
        .expect("escribir");

        let (ajustes, aviso) = Ajustes::cargar(dir.ruta());
        assert_eq!(aviso, None);
        assert_eq!(ajustes.resolucion, 0);
        assert_eq!(ajustes.fps, 30);
        assert_eq!(ajustes.calidad, 1);
        assert_eq!(ajustes.codec, 0);
        assert_eq!(ajustes.cuenta_atras, 3);
        assert_eq!(ajustes.volumen_mic, 1.0);
        assert_eq!(ajustes.volumen_sistema, 1.0);
        assert_eq!(ajustes.tema, 2);
        assert_eq!(ajustes.tipo_fuente, 0);
        assert!(!ajustes.mic);
        assert_eq!(ajustes.pantalla.as_deref(), Some("mi-pantalla"));
        assert_eq!(ajustes.area, None);
    }

    #[test]
    fn un_campo_con_tipo_equivocado_no_borra_los_demas() {
        let dir = DirTemporal::nuevo("tipos");
        let ruta = dir.ruta().join(ARCHIVO);
        fs::write(
            &ruta,
            json!({
                "fps": "rapido",
                "hardware": "si",
                "cursor": false,
                "volumen_mic": null,
                "microfono": 42,
                "carpeta": 123,
                "pantalla": ["no"],
                "posicion_ventana": [1, 2, 3],
                "posicion_barra": [-50, 70],
                "atajos": { "grabar": null, "pausar": 42, "finalizar": "Ctrl+Shift+F" },
                "tema": 1,
                "mostrar_barra": false
            })
            .to_string(),
        )
        .expect("escribir");

        let (ajustes, aviso) = Ajustes::cargar(dir.ruta());
        assert_eq!(aviso, None);
        assert_eq!(ajustes.fps, 30);
        assert!(ajustes.hardware);
        assert!(!ajustes.cursor);
        assert_eq!(ajustes.volumen_mic, 1.0);
        assert_eq!(ajustes.microfono, None);
        assert_eq!(ajustes.carpeta, Ajustes::default().carpeta);
        assert_eq!(ajustes.pantalla, None);
        assert_eq!(ajustes.posicion_ventana, None);
        assert_eq!(ajustes.posicion_barra, Some((-50, 70)));
        assert_eq!(ajustes.atajos.grabar, None);
        assert_eq!(ajustes.atajos.pausar.as_deref(), Some("Ctrl+Alt+P"));
        assert_eq!(ajustes.atajos.finalizar.as_deref(), Some("Ctrl+Shift+F"));
        assert_eq!(ajustes.atajos.barra.as_deref(), Some("Ctrl+Alt+H"));
        assert_eq!(ajustes.tema, 1);
        assert!(!ajustes.mostrar_barra);
    }

    #[test]
    fn un_volumen_desbordado_a_infinito_se_corrige() {
        let dir = DirTemporal::nuevo("infinito");
        let ruta = dir.ruta().join(ARCHIVO);
        fs::write(
            &ruta,
            r#"{"volumen_mic": 1e39, "volumen_sistema": 1.5, "tema": 2}"#,
        )
        .expect("escribir");

        let (ajustes, _) = Ajustes::cargar(dir.ruta());
        assert_eq!(ajustes.volumen_mic, 1.0);
        assert_eq!(ajustes.volumen_sistema, 1.5);
        assert_eq!(ajustes.tema, 2);
    }

    #[test]
    fn guardar_un_volumen_nan_no_falla_y_al_cargar_se_corrige() {
        let dir = DirTemporal::nuevo("nan");
        let ajustes = Ajustes {
            volumen_mic: f32::NAN,
            tema: 2,
            ..Ajustes::default()
        };
        ajustes.guardar(dir.ruta()).expect("guardar");
        let texto = fs::read_to_string(dir.ruta().join(ARCHIVO)).expect("leer");
        let valor: Value = serde_json::from_str(&texto).expect("json válido");
        assert!(valor["volumen_mic"].is_null());

        let (leidos, aviso) = Ajustes::cargar(dir.ruta());
        assert_eq!(aviso, None);
        assert_eq!(leidos.volumen_mic, 1.0);
        assert_eq!(leidos.tema, 2);
    }

    #[test]
    fn guardar_deja_json_legible_y_sin_temporales() {
        let dir = DirTemporal::nuevo("temporales");
        Ajustes::default().guardar(dir.ruta()).expect("guardar");

        let nombres: Vec<String> = fs::read_dir(dir.ruta())
            .expect("leer carpeta")
            .map(|entrada| {
                entrada
                    .expect("entrada")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        assert_eq!(nombres, vec![ARCHIVO.to_string()]);
        let texto = fs::read_to_string(dir.ruta().join(ARCHIVO)).expect("leer");
        let valor: Value = serde_json::from_str(&texto).expect("json válido");
        assert_eq!(valor["fps"], json!(30));
        assert_eq!(valor["atajos"]["grabar"], json!("Ctrl+Alt+R"));
    }

    #[test]
    fn guardar_crea_la_carpeta_si_no_existe() {
        let dir = DirTemporal::nuevo("crear-carpeta");
        let carpeta = dir.ruta().join("sub").join("carpeta");
        let ajustes = Ajustes {
            tema: 2,
            ..Ajustes::default()
        };
        ajustes.guardar(&carpeta).expect("guardar");
        let (leidos, aviso) = Ajustes::cargar(&carpeta);
        assert_eq!(aviso, None);
        assert_eq!(leidos, ajustes);
    }

    #[cfg(windows)]
    #[test]
    fn guardar_reintenta_si_otro_proceso_tiene_el_destino_abierto() {
        use std::os::windows::fs::OpenOptionsExt;

        let dir = DirTemporal::nuevo("reintento");
        let primero = Ajustes {
            tema: 1,
            ..Ajustes::default()
        };
        primero.guardar(dir.ruta()).expect("guardar inicial");

        let ruta = dir.ruta().join(ARCHIVO);
        let abierto = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&ruta)
            .expect("abrir sin compartir");
        let hilo = thread::spawn(move || {
            thread::sleep(Duration::from_millis(80));
            drop(abierto);
        });

        let segundo = Ajustes {
            tema: 2,
            fps: 60,
            ..Ajustes::default()
        };
        segundo.guardar(dir.ruta()).expect("guardar con reintento");
        hilo.join().expect("cerrar hilo");

        let (leidos, aviso) = Ajustes::cargar(dir.ruta());
        assert_eq!(aviso, None);
        assert_eq!(leidos, segundo);
    }

    #[test]
    fn guardador_agrupa_cambios_y_guarda_tras_400_ms() {
        let dir = DirTemporal::nuevo("guardador");
        let guardador = Guardador::nuevo(dir.ruta());
        let base = Ajustes {
            fps: 60,
            ..Ajustes::default()
        };
        for tema in [1, 2, 1, 2, 0, 2] {
            guardador.guardar(Ajustes {
                tema,
                ..base.clone()
            });
            thread::sleep(Duration::from_millis(30));
        }
        // Aún no han pasado 400 ms desde el último cambio.
        assert!(!dir.ruta().join(ARCHIVO).exists());

        let mut leidos = None;
        for _ in 0..100 {
            let (cargados, _) = Ajustes::cargar(dir.ruta());
            if dir.ruta().join(ARCHIVO).exists() {
                leidos = Some(cargados);
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        let leidos = leidos.expect("debería haberse guardado");
        assert_eq!(leidos.tema, 2);
        assert_eq!(leidos.fps, 60);
        assert_eq!(guardador.ultimo_error(), None);
    }

    #[test]
    fn cerrar_escribe_lo_pendiente_sin_esperar_al_agrupado() {
        let dir = DirTemporal::nuevo("cerrar");
        let mut guardador = Guardador::nuevo(dir.ruta());
        let ajustes = Ajustes {
            tema: 1,
            ..Ajustes::default()
        };
        guardador.guardar(ajustes.clone());

        let inicio = Instant::now();
        guardador.cerrar();
        assert!(inicio.elapsed() < ESPERA_AGRUPADO);
        let (leidos, aviso) = Ajustes::cargar(dir.ruta());
        assert_eq!(aviso, None);
        assert_eq!(leidos, ajustes);
    }

    #[test]
    fn soltar_el_guardador_tambien_escribe_lo_pendiente() {
        let dir = DirTemporal::nuevo("drop");
        {
            let guardador = Guardador::nuevo(dir.ruta());
            let ajustes = Ajustes {
                calidad: 2,
                ..Ajustes::default()
            };
            guardador.guardar(ajustes);
        }
        let (leidos, _) = Ajustes::cargar(dir.ruta());
        assert_eq!(leidos.calidad, 2);
    }
}
