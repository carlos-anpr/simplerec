//! Une la interfaz con el motor. Todo lo de aquí corre en el hilo de la interfaz; lo que tarda
//! (abrir dispositivos, empezar, cerrar el archivo, miniaturas) va a otros hilos y vuelve con [`en_ui`].

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::Duration;

use simplerec_engine as motor;
use motor::{AudioConfig, AudioHub, Codec, Quality, RecordRequest, Recorder, Region, Resolution, Source, SourceId};
use slint::winit_030::{EventResult, WinitWindowAccessor, winit::event::WindowEvent};
use slint::{CloseRequestResponse, ComponentHandle, Image, ModelRc, PhysicalPosition, PhysicalSize, SharedString, Timer, TimerMode, VecModel};

use crate::ajustes::{self, Ajustes, Guardador};
use crate::atajos::{Atajos, Combinacion};
use crate::ui::{
    Acciones, Ajustes as UiAjustes, Area, Atajo, Bandeja, Barra, Estado, Fase, Fuente, Fuentes, Resultado, SelectorArea, TipoFuente,
    VentanaPrincipal, Vista,
};
use crate::{formato, miniaturas, sistema};

/// Por debajo no se empieza: no daría ni para cerrar bien el archivo.
const ESPACIO_MINIMO: u64 = 300 << 20;
/// Lo más que se espera al disco al salir.
const PLAZO_SALIDA: Duration = Duration::from_secs(60);
const MINIATURA: (u32, u32) = (640, 360);
const MINIATURA_LISTA: (u32, u32) = (320, 180);
const ACCIONES: [&str; 5] = ["Empezar a grabar", "Pausar o reanudar", "Finalizar", "Mostrar u ocultar la barra", "Silenciar el micrófono"];

thread_local! {
    static CONTROL: RefCell<Option<Rc<Control>>> = const { RefCell::new(None) };
}

thread_local! {
    static AUXILIAR: Cell<bool> = const { Cell::new(false) };
}

/// Crea la barra o el selector: nacen fuera de las capturas y de la barra de tareas, y sin quitar
/// el foco. Al crearse, Slint aún no le ha puesto a la ventana su título: por él no se distinguen.
fn auxiliar<T>(crear: impl FnOnce() -> T) -> T {
    AUXILIAR.set(true);
    let hecha = crear();
    AUXILIAR.set(false);
    hecha
}

pub fn creando_auxiliar() -> bool {
    AUXILIAR.get()
}

/// Ejecuta algo en el hilo de la interfaz, desde cualquier hilo.
pub fn en_ui(f: impl FnOnce(&Rc<Control>) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || {
        let control = CONTROL.with(|c| c.borrow().clone());
        if let Some(c) = control {
            f(&c);
        }
    });
}

enum Grabacion {
    Reposo,
    Cuenta { quedan: i32, peticion: Box<RecordRequest> },
    /// El motor está arrancando; si se cancela, se descarta en cuanto responda.
    Preparando { cancelada: bool },
    Activa { grabadora: Box<Recorder>, _marco: Option<motor::sys::RegionBorder> },
    Guardando,
}

type Orden = Box<dyn FnOnce(&AudioHub) + Send>;

pub struct Control {
    principal: VentanaPrincipal,
    barra: Barra,
    bandeja: Bandeja,
    selector: RefCell<Option<SelectorArea>>,
    datos: PathBuf,
    ajustes: RefCell<Ajustes>,
    guardador: RefCell<Option<Guardador>>,
    atajos: RefCell<Option<Atajos>>,
    audio: Arc<AudioHub>,
    /// Un solo hilo abre y cierra dispositivos y empieza y acaba grabaciones: así van en orden.
    obrero: mpsc::Sender<Orden>,
    audio_abierto: Cell<bool>,
    pantallas: RefCell<Vec<Source>>,
    ventanas: RefCell<Vec<Source>>,
    microfonos: RefCell<Vec<motor::AudioDevice>>,
    salidas: RefCell<Vec<motor::AudioDevice>>,
    /// Descarta las respuestas de una lista de fuentes anterior.
    vuelta: Cell<u64>,
    grabacion: RefCell<Grabacion>,
    barra_visible: Cell<bool>,
    silenciado: Cell<bool>,
    /// Se está renombrando o borrando el último vídeo.
    ocupado: Cell<bool>,
    /// La última consulta de espacio libre: las anteriores ya no valen.
    consulta: Cell<u64>,
    ultimo: RefCell<Option<PathBuf>>,
    saliendo: Cell<bool>,
    reloj: Timer,
    segundero: Timer,
    fin_aviso: Timer,
}

/// En la ventana principal y en la barra: cada ventana de Slint tiene su copia de los globales.
macro_rules! en_todas {
    ($self:ident, $e:ident => $cuerpo:expr) => {{
        { let $e = $self.principal.global::<Estado>(); $cuerpo; }
        { let $e = $self.barra.global::<Estado>(); $cuerpo; }
    }};
}

impl Control {
    pub fn nuevo(datos: PathBuf) -> Result<Rc<Self>, Box<dyn std::error::Error>> {
        let (ajustes, aviso) = Ajustes::cargar(&datos);
        let audio = Arc::new(AudioHub::new());
        let (obrero, ordenes) = mpsc::channel::<Orden>();
        thread::Builder::new().name("obrero".into()).spawn({
            let audio = audio.clone();
            move || ordenes.into_iter().for_each(|orden| orden(&audio))
        })?;
        let control = Rc::new(Self {
            principal: VentanaPrincipal::new()?,
            barra: auxiliar(Barra::new)?,
            bandeja: Bandeja::new()?,
            selector: RefCell::default(),
            guardador: RefCell::new(Some(Guardador::nuevo(datos.clone()))),
            datos,
            ajustes: RefCell::new(ajustes),
            atajos: RefCell::default(),
            audio,
            obrero,
            audio_abierto: Cell::new(false),
            pantallas: RefCell::default(),
            ventanas: RefCell::default(),
            microfonos: RefCell::default(),
            salidas: RefCell::default(),
            vuelta: Cell::new(0),
            grabacion: RefCell::new(Grabacion::Reposo),
            barra_visible: Cell::new(false),
            silenciado: Cell::new(false),
            ocupado: Cell::new(false),
            consulta: Cell::new(0),
            ultimo: RefCell::default(),
            saliendo: Cell::new(false),
            reloj: Timer::default(),
            segundero: Timer::default(),
            fin_aviso: Timer::default(),
        });
        CONTROL.with(|c| *c.borrow_mut() = Some(control.clone()));
        control.conectar();
        control.ajustes_a_ui();
        if let Some(aviso) = aviso {
            control.avisar(aviso, true);
        }
        Ok(control)
    }

    pub fn arrancar(self: &Rc<Self>) {
        self.mostrar_principal();
        *self.atajos.borrow_mut() = Some(Atajos::nuevo(|accion| {
            en_ui(move |c| match accion {
                0 => c.grabar(),
                1 => c.pausar(),
                2 => c.finalizar(),
                3 => c.alternar_barra(),
                4 => c.silenciar(),
                _ => {}
            });
        }));
        self.registrar_atajos();
        let datos = self.datos.clone();
        thread::spawn(move || {
            let recuperadas = motor::recovery::recover(&datos);
            if let Some(mala) = recuperadas.iter().find(|r| !r.ok) {
                let texto = format!("No se pudo recuperar «{}»: {}", nombre_de(&mala.path), mala.message);
                en_ui(move |c| c.avisar(texto, true));
                return;
            }
            let texto = match &recuperadas[..] {
                [] => return,
                [una] => format!("Se ha recuperado «{}», que se cortó antes de terminar", nombre_de(&una.path)),
                varias => format!("Se han recuperado {} grabaciones que se cortaron", varias.len()),
            };
            en_ui(move |c| c.avisar(texto, false));
        });
    }

    /// Último paso, ya sin bucle de eventos.
    pub fn terminar(self: &Rc<Self>) {
        self.guardar_ajustes();
        if let Some(mut g) = self.guardador.take() {
            g.cerrar();
        }
        self.atajos.take();
        CONTROL.with(|c| c.take());
    }

    // ---- Conexiones ----

    fn conectar(self: &Rc<Self>) {
        // Cada retrollamada toma el control actual: no hay ciclos de referencias.
        macro_rules! al {
            ($ventana:expr, $global:ty, $($poner:ident => |$c:ident $(, $arg:ident)*| $cuerpo:expr;)*) => {{
                let g = $ventana.global::<$global>();
                $( g.$poner({
                    let d = Rc::downgrade(self);
                    move |$($arg),*| if let Some($c) = d.upgrade() { $cuerpo; }
                }); )*
            }};
        }
        al!(self.principal, Acciones,
            on_grabar => |c| c.grabar();
            on_silenciar => |c| c.silenciar();
            on_arrastrar => |c| sistema::arrastrar(c.principal.window());
            on_minimizar => |c| c.principal.window().set_minimized(true);
            on_cerrar => |c| c.salir();
            on_abrir_video => |c| c.con_ultimo(motor::sys::open_file);
            on_mostrar_en_carpeta => |c| c.con_ultimo(motor::sys::show_in_folder);
            on_copiar_video => |c| c.copiar();
            on_renombrar => |c, nombre| c.renombrar(&nombre);
            on_descartar => |c| c.descartar();
            on_nueva => |c| c.ir_a(Vista::Inicio);
            on_cerrar_aviso => |c| c.quitar_aviso();
        );
        al!(self.barra, Acciones,
            on_grabar => |c| c.grabar();
            on_pausar => |c| c.pausar();
            on_finalizar => |c| c.finalizar();
            on_silenciar => |c| c.silenciar();
            on_ocultar_barra => |c| c.alternar_barra();
            on_arrastrar_barra => |c| sistema::arrastrar(c.barra.window());
        );
        al!(self.principal, Fuentes,
            on_elegir_tipo => |c, tipo| c.elegir_tipo(tipo);
            on_elegir_pantalla => |c, i| c.elegir_pantalla(i);
            on_elegir_ventana => |c, i| c.elegir_ventana(i);
            on_dibujar_area => |c| c.dibujar_area();
            on_refrescar => |c| c.refrescar_fuentes();
        );
        al!(self.principal, UiAjustes,
            on_cambiado => |c| c.ajustes_de_ui();
            on_elegir_carpeta => |c| c.elegir_carpeta();
            on_abrir_carpeta => |c| c.abrir_carpeta();
            on_escuchar_atajo => |c, fila| c.escuchar_atajo(fila);
            on_tecla_atajo => |c, texto, ctrl, alt, mayus, win| c.tecla_atajo(&texto, ctrl, alt, mayus, win);
            on_borrar_atajo => |c, fila| c.poner_atajo(fila, None);
            on_restaurar_atajos => |c| c.restaurar_atajos();
        );
        macro_rules! bandeja {
            ($($poner:ident => |$c:ident| $cuerpo:expr;)*) => { $( self.bandeja.$poner({
                let d = Rc::downgrade(self);
                move || if let Some($c) = d.upgrade() { $cuerpo; }
            }); )* };
        }
        bandeja!(
            on_mostrar => |c| c.mostrar_principal();
            on_grabar => |c| c.grabar();
            on_pausar => |c| c.pausar();
            on_finalizar => |c| c.finalizar();
            on_barra => |c| c.alternar_barra();
            on_salir => |c| c.salir();
        );

        let d = Rc::downgrade(self);
        self.principal.window().on_close_requested(move || {
            if let Some(c) = d.upgrade() {
                c.salir();
            }
            CloseRequestResponse::KeepWindowShown
        });
        self.barra.window().on_close_requested(|| CloseRequestResponse::KeepWindowShown);
        let d = Rc::downgrade(self);
        self.principal.window().on_winit_window_event(move |_, evento| {
            if let Some(c) = d.upgrade() {
                match evento {
                    WindowEvent::Focused(true) => {
                        c.sincronizar_audio();
                        if c.principal.global::<Estado>().get_vista() == Vista::Inicio && c.en_reposo() {
                            c.refrescar_fuentes();
                        }
                    }
                    WindowEvent::ThemeChanged(_) => c.aplicar_tema(),
                    _ => {}
                }
            }
            EventResult::Propagate
        });
    }

    // ---- Ventanas ----

    pub fn mostrar_principal(self: &Rc<Self>) {
        if !self.en_reposo() {
            return;
        }
        if let Some(s) = &*self.selector.borrow() {
            sistema::al_frente(s.window());
            return;
        }
        let ventana = self.principal.window();
        if let Some((x, y)) = self.ajustes.borrow().posicion_ventana
            && sistema::se_veria((x, y), (440, 660))
        {
            ventana.set_position(PhysicalPosition::new(x, y));
        }
        if let Err(e) = self.principal.show() {
            eprintln!("no se pudo mostrar la ventana: {e}");
            return;
        }
        ventana.set_minimized(false);
        // La ventana de Windows puede crearse en la siguiente vuelta del bucle.
        let d = Rc::downgrade(self);
        Timer::single_shot(Duration::ZERO, move || {
            if let Some(c) = d.upgrade() {
                c.aplicar_tema();
                c.principal_en_capturas();
                sistema::al_frente(c.principal.window());
                c.sincronizar_audio();
                c.refrescar_fuentes();
            }
        });
    }

    fn ocultar_principal(&self) {
        self.recordar_posicion();
        // Windows la desvanece al ocultarla: sin esto, saldría en los primeros fotogramas.
        sistema::ocultar_en_capturas(self.principal.window(), true);
        let _ = self.principal.hide();
    }

    /// Mientras se ve, la ventana sale en las capturas de otros programas como cualquier otra.
    fn principal_en_capturas(&self) {
        if self.en_reposo() && self.selector.borrow().is_none() && self.principal.window().is_visible() {
            sistema::ocultar_en_capturas(self.principal.window(), false);
        }
    }

    fn recordar_posicion(&self) {
        let ventana = self.principal.window();
        if ventana.is_visible() && !ventana.is_minimized() {
            let p = ventana.position();
            self.ajustes.borrow_mut().posicion_ventana = Some((p.x, p.y));
        }
    }

    fn mostrar_barra(self: &Rc<Self>, monitor: isize) {
        if self.barra_visible.replace(true) {
            return;
        }
        let ventana = self.barra.window();
        if self.barra.show().is_err() {
            self.barra_visible.set(false);
            return;
        }
        let guardada = self.ajustes.borrow().posicion_barra;
        let d = Rc::downgrade(self);
        let colocar = move || {
            let Some(c) = d.upgrade() else { return };
            let ventana = c.barra.window();
            sistema::no_activar(ventana);
            sistema::ocultar_en_capturas(ventana, true);
            let PhysicalSize { width, height, .. } = ventana.size();
            let (ancho, alto) = (width as i32, height as i32);
            let sitio = guardada.filter(|&p| sistema::se_veria(p, (ancho, alto))).or_else(|| {
                let (x, y, w, h) = sistema::zona_de_trabajo(monitor)?;
                Some((x + (w - ancho) / 2, y + h - alto - 12))
            });
            if let Some((x, y)) = sitio {
                ventana.set_position(PhysicalPosition::new(x, y));
            }
        };
        if ventana.has_winit_window() { colocar() } else { Timer::single_shot(Duration::ZERO, colocar) }
    }

    fn ocultar_barra(&self) {
        if self.barra_visible.replace(false) {
            let p = self.barra.window().position();
            self.ajustes.borrow_mut().posicion_barra = Some((p.x, p.y));
            let _ = self.barra.hide();
        }
    }

    fn alternar_barra(self: &Rc<Self>) {
        if self.en_reposo() {
            return;
        }
        if self.barra_visible.get() {
            self.ocultar_barra();
        } else {
            self.mostrar_barra(self.monitor_actual().unwrap_or(0));
        }
    }

    fn ir_a(self: &Rc<Self>, vista: Vista) {
        self.principal.global::<Estado>().set_vista(vista);
        self.sincronizar_audio();
        if vista == Vista::Inicio {
            self.refrescar_fuentes();
        }
    }

    fn aplicar_tema(&self) {
        use slint::winit_030::winit::window::Theme;
        let ventana = self.principal.window();
        let oscuro = match self.ajustes.borrow().tema {
            1 => false,
            2 => true,
            _ => ventana.with_winit_window(|w| w.theme()).flatten() != Some(Theme::Light),
        };
        en_todas!(self, e => e.set_tema_oscuro(oscuro));
        sistema::vestir(ventana, oscuro);
    }

    fn avisar(self: &Rc<Self>, texto: impl Into<SharedString>, error: bool) {
        let e = self.principal.global::<Estado>();
        e.set_aviso(texto.into());
        e.set_aviso_es_error(error);
        let d = Rc::downgrade(self);
        self.fin_aviso.start(TimerMode::SingleShot, Duration::from_secs(if error { 12 } else { 5 }), move || {
            if let Some(c) = d.upgrade() {
                c.quitar_aviso();
            }
        });
    }

    fn quitar_aviso(&self) {
        self.fin_aviso.stop();
        self.principal.global::<Estado>().set_aviso("".into());
    }

    // ---- Audio ----

    fn en_reposo(&self) -> bool {
        matches!(*self.grabacion.borrow(), Grabacion::Reposo)
    }

    fn configuracion_audio(&self) -> (AudioConfig, AudioConfig) {
        let a = self.ajustes.borrow();
        (
            AudioConfig { enabled: a.mic, device: a.microfono.clone(), gain: a.volumen_mic, denoise: a.reducir_ruido },
            AudioConfig { enabled: a.sistema, device: a.salida.clone(), gain: a.volumen_sistema, denoise: false },
        )
    }

    /// El micrófono solo está abierto mientras se graba o se ve su medidor: Windows enseña
    /// al usuario qué programa lo usa, y así no gasta nada con la ventana guardada.
    fn sincronizar_audio(self: &Rc<Self>) {
        let ventana = self.principal.window();
        let se_ve = ventana.is_visible() && !ventana.is_minimized() && self.principal.global::<Estado>().get_vista() != Vista::Fin;
        let hace_falta = se_ve || !self.en_reposo();
        let (mic, sistema) = self.configuracion_audio();
        if hace_falta {
            self.ordenar(move |audio| {
                audio.set_mic(mic);
                audio.set_system(sistema);
            });
        } else if self.audio_abierto.get() {
            let cerrado = |c: AudioConfig| AudioConfig { enabled: false, ..c };
            self.ordenar(move |audio| {
                audio.set_mic(cerrado(mic));
                audio.set_system(cerrado(sistema));
            });
        }
        self.audio_abierto.set(hace_falta);
        self.poner_en_hora();
    }

    fn ordenar(&self, orden: impl FnOnce(&AudioHub) + Send + 'static) {
        let _ = self.obrero.send(Box::new(orden));
    }

    fn silenciar(&self) {
        // Solo grabando: en la ventana no se vería que está silenciado.
        if self.ajustes.borrow().mic && !self.en_reposo() {
            self.fijar_silencio(!self.silenciado.get());
        }
    }

    fn fijar_silencio(&self, silenciado: bool) {
        self.silenciado.set(silenciado);
        self.audio.mute_mic(silenciado);
        en_todas!(self, e => e.set_mic_silenciado(silenciado));
    }

    /// El temporizador que mueve medidores y tiempo, solo mientras algo se ve o se graba. En la barra va
    /// más despacio: cada redibujado hace trabajar al escritorio, y con él a la captura.
    fn poner_en_hora(self: &Rc<Self>) {
        let grabando = !self.en_reposo();
        if !self.audio_abierto.get() {
            self.reloj.stop();
            return;
        }
        let cada = Duration::from_millis(if grabando { 80 } else { 33 });
        if self.reloj.running() && self.reloj.interval() == cada {
            return;
        }
        let d = Rc::downgrade(self);
        self.reloj.start(TimerMode::Repeated, cada, move || {
            if let Some(c) = d.upgrade() {
                c.latido();
            }
        });
    }

    fn latido(self: &Rc<Self>) {
        if self.en_reposo() && self.principal.window().is_minimized() {
            self.sincronizar_audio();
            return;
        }
        let niveles = self.audio.levels();
        let errores = self.audio.errors();
        let silenciado = self.silenciado.get();
        en_todas!(self, e => {
            e.set_nivel_mic(if silenciado { 0.0 } else { nivel(niveles.mic) });
            e.set_nivel_sistema(nivel(niveles.system));
            e.set_error_mic(errores.mic.as_deref().unwrap_or_default().into());
            e.set_error_sistema(errores.system.as_deref().unwrap_or_default().into());
        });
        let estado = match &*self.grabacion.borrow() {
            Grabacion::Activa { grabadora, .. } => grabadora.status(),
            _ => return,
        };
        let tiempo = SharedString::from(formato::tiempo(estado.elapsed));
        en_todas!(self, e => e.set_tiempo(tiempo.clone()));
        if estado.ended.is_some() {
            self.finalizar();
        }
    }

    // ---- Fuentes ----

    fn refrescar_fuentes(self: &Rc<Self>) {
        let vuelta = self.vuelta.get() + 1;
        self.vuelta.set(vuelta);
        self.principal.global::<Fuentes>().set_cargando(true);
        // Las miniaturas enseñan lo que se va a grabar, y esta ventana no estará.
        sistema::ocultar_en_capturas(self.principal.window(), true);
        thread::spawn(move || {
            let (pantallas, ventanas): (Vec<_>, Vec<_>) = motor::list_sources().into_iter().partition(|s| matches!(s.id, SourceId::Monitor(_)));
            let ventanas: Vec<_> = ventanas.into_iter().filter(|s| !matches!(s.id, SourceId::Window(h) if sistema::es_nuestra(h))).collect();
            let (microfonos, salidas) = (motor::list_microphones(), motor::list_outputs());
            let ids: Vec<_> = pantallas.iter().chain(&ventanas).map(|s| s.id).collect();
            en_ui(move |c| c.fuentes_listas(vuelta, pantallas, ventanas, microfonos, salidas));
            // Las miniaturas van llegando después, de una en una: la lista no las espera.
            let mut pantallas_hechas = false;
            for id in ids {
                if matches!(id, SourceId::Window(_)) && !std::mem::replace(&mut pantallas_hechas, true) {
                    en_ui(move |c| c.miniaturas_hechas(vuelta));
                }
                let imagen = match id {
                    SourceId::Monitor(m) => miniaturas::de_pantalla(m, MINIATURA),
                    SourceId::Window(v) => miniaturas::de_ventana(v, MINIATURA_LISTA),
                };
                en_ui(move |c| c.miniatura_lista(vuelta, id, imagen));
            }
            en_ui(move |c| c.miniaturas_hechas(vuelta));
        });
    }

    fn miniaturas_hechas(&self, vuelta: u64) {
        if vuelta == self.vuelta.get() {
            self.principal_en_capturas();
        }
    }

    fn fuentes_listas(
        self: &Rc<Self>,
        vuelta: u64,
        pantallas: Vec<Source>,
        ventanas: Vec<Source>,
        microfonos: Vec<motor::AudioDevice>,
        salidas: Vec<motor::AudioDevice>,
    ) {
        if vuelta != self.vuelta.get() {
            return;
        }
        let g = self.principal.global::<Fuentes>();
        let ventana_antes = usize::try_from(g.get_ventana()).ok().and_then(|i| self.ventanas.borrow().get(i).map(|s| s.id));
        // La miniatura anterior se queda hasta que llegue la nueva, para que nada parpadee.
        let filas = |nuevas: &[Source], antes: &[Source], modelo: ModelRc<Fuente>| {
            use slint::Model;
            let filas: Vec<Fuente> = nuevas
                .iter()
                .map(|s| {
                    let vieja = antes.iter().position(|a| a.id == s.id).and_then(|i| modelo.row_data(i));
                    let (miniatura, con_miniatura) = vieja.map_or((Image::default(), false), |f| (f.miniatura, f.con_miniatura));
                    Fuente { nombre: nombre_corto(s).into(), detalle: s.detail.as_str().into(), miniatura, con_miniatura }
                })
                .collect();
            ModelRc::new(VecModel::from(filas))
        };
        g.set_pantallas(filas(&pantallas, &self.pantallas.borrow(), g.get_pantallas()));
        g.set_ventanas(filas(&ventanas, &self.ventanas.borrow(), g.get_ventanas()));
        let elegida = self.ajustes.borrow().pantalla.clone();
        let pantalla = pantallas
            .iter()
            .position(|s| Some(&s.stable_id) == elegida.as_ref())
            .or_else(|| pantallas.iter().position(|s| s.primary))
            .unwrap_or(0);
        g.set_pantalla(if pantallas.is_empty() { -1 } else { pantalla as i32 });
        g.set_ventana(ventana_antes.and_then(|id| ventanas.iter().position(|s| s.id == id)).map_or(-1, |i| i as i32));
        g.set_cargando(false);
        *self.pantallas.borrow_mut() = pantallas;
        *self.ventanas.borrow_mut() = ventanas;

        let u = self.principal.global::<UiAjustes>();
        let nombres = |lista: &[motor::AudioDevice]| -> ModelRc<SharedString> {
            let todos = std::iter::once("Predeterminado".into()).chain(lista.iter().map(|d| d.name.as_str().into()));
            ModelRc::new(VecModel::from(todos.collect::<Vec<SharedString>>()))
        };
        let puesto = |lista: &[motor::AudioDevice], id: &Option<String>| lista.iter().position(|d| Some(&d.id) == id.as_ref()).map_or(0, |i| i as i32 + 1);
        u.set_microfonos(nombres(&microfonos));
        u.set_salidas(nombres(&salidas));
        {
            let a = self.ajustes.borrow();
            u.set_microfono(puesto(&microfonos, &a.microfono));
            u.set_salida(puesto(&salidas, &a.salida));
        }
        *self.microfonos.borrow_mut() = microfonos;
        *self.salidas.borrow_mut() = salidas;
        self.fuente_cambiada();
    }

    fn miniatura_lista(&self, vuelta: u64, id: SourceId, imagen: Option<miniaturas::Imagen>) {
        use slint::Model;
        if vuelta != self.vuelta.get() {
            return;
        }
        let g = self.principal.global::<Fuentes>();
        let (lista, modelo) = match id {
            SourceId::Monitor(_) => (&self.pantallas, g.get_pantallas()),
            SourceId::Window(_) => (&self.ventanas, g.get_ventanas()),
        };
        let Some(i) = lista.borrow().iter().position(|s| s.id == id) else { return };
        if let (Some(mut fila), Some(imagen)) = (modelo.row_data(i), imagen) {
            fila.miniatura = a_imagen(&imagen);
            fila.con_miniatura = true;
            modelo.set_row_data(i, fila);
        }
    }

    fn elegir_tipo(self: &Rc<Self>, tipo: TipoFuente) {
        self.principal.global::<Fuentes>().set_tipo(tipo);
        self.ajustes.borrow_mut().tipo_fuente = tipo as u32;
        self.fuente_cambiada();
        self.guardar_ajustes();
        if tipo == TipoFuente::Area && self.area_elegida().is_none() {
            self.dibujar_area();
        }
    }

    fn elegir_pantalla(self: &Rc<Self>, i: i32) {
        self.principal.global::<Fuentes>().set_pantalla(i);
        if let Some(s) = usize::try_from(i).ok().and_then(|i| self.pantallas.borrow().get(i).cloned()) {
            self.ajustes.borrow_mut().pantalla = Some(s.stable_id);
        }
        self.fuente_cambiada();
        self.guardar_ajustes();
    }

    fn elegir_ventana(self: &Rc<Self>, i: i32) {
        self.principal.global::<Fuentes>().set_ventana(i);
        self.fuente_cambiada();
    }

    fn pantalla_elegida(&self) -> Option<Source> {
        let i = self.principal.global::<Fuentes>().get_pantalla();
        self.pantallas.borrow().get(usize::try_from(i).ok()?).cloned()
    }

    /// El área guardada, si su monitor sigue conectado y cabe en él.
    fn area_elegida(&self) -> Option<(Source, Region)> {
        let a = self.ajustes.borrow();
        let area = a.area.as_ref()?;
        let pantalla = self.pantallas.borrow().iter().find(|s| s.stable_id == area.pantalla)?.clone();
        let cabe = area.x + area.ancho <= pantalla.size.0 && area.y + area.alto <= pantalla.size.1;
        cabe.then_some((pantalla, Region { x: area.x, y: area.y, width: area.ancho, height: area.alto }))
    }

    fn fuente_elegida(&self) -> Result<(Source, Option<Region>), &'static str> {
        let g = self.principal.global::<Fuentes>();
        match g.get_tipo() {
            TipoFuente::Pantalla => self.pantalla_elegida().map(|s| (s, None)).ok_or("No hay ninguna pantalla que grabar"),
            TipoFuente::Ventana => usize::try_from(g.get_ventana())
                .ok()
                .and_then(|i| self.ventanas.borrow().get(i).cloned())
                .map(|s| (s, None))
                .ok_or("Elige la ventana que quieres grabar"),
            TipoFuente::Area => self.area_elegida().map(|(s, r)| (s, Some(r))).ok_or("Dibuja el área que quieres grabar"),
        }
    }

    fn monitor_actual(&self) -> Option<isize> {
        Some(match self.fuente_elegida().ok()?.0.id {
            SourceId::Monitor(m) => m,
            SourceId::Window(v) => sistema::monitor_de_ventana(v),
        })
    }

    /// Lo que depende de qué se graba: resumen, espacio, códecs y la miniatura del área.
    fn fuente_cambiada(self: &Rc<Self>) {
        let g = self.principal.global::<Fuentes>();
        let area = self.area_elegida();
        g.set_area(area.as_ref().map_or_else(SharedString::new, |(_, r)| format!("{} × {}", r.width, r.height).into()));
        if let Some((pantalla, r)) = area
            && g.get_tipo() == TipoFuente::Area
            && let SourceId::Monitor(m) = pantalla.id
        {
            thread::spawn(move || {
                let imagen = miniaturas::de_area(m, r.x, r.y, r.width, r.height, MINIATURA);
                en_ui(move |c| {
                    if let Some(i) = imagen {
                        c.principal.global::<Fuentes>().set_area_miniatura(a_imagen(&i));
                    }
                });
            });
        }
        self.resumir();
        if let Ok((fuente, _)) = self.fuente_elegida() {
            thread::spawn(move || {
                let puede = motor::capabilities(fuente.id);
                en_ui(move |c| {
                    let u = c.principal.global::<UiAjustes>();
                    u.set_hevc_disponible(puede.hevc_hw);
                    u.set_codificador(puede.encoder_name.trim_end_matches(" Encoder MFT").into());
                });
            });
        }
    }

    fn resumir(&self) {
        let a = self.ajustes.borrow();
        let tamano = self.fuente_elegida().ok().map(|(s, r)| r.map_or(s.size, |r| (r.width, r.height)));
        let salida = tamano.map(|t| resolucion(a.resolucion).apply(t));
        let e = self.principal.global::<Estado>();
        let imagen = match (a.resolucion, salida) {
            (0, Some((w, h))) => format!("{w}×{h}"),
            (i, _) => ["Original", "1440p", "1080p", "720p"][i.min(3) as usize].into(),
        };
        let calidad_texto = ["Media", "Alta", "Máxima"][a.calidad.min(2) as usize];
        e.set_resumen_video(format!("{imagen} · {} fps · {calidad_texto}", a.fps).into());
        let (w, h) = salida.unwrap_or((1920, 1080));
        let bits = u64::from(calidad(a.calidad).bitrate(w, h, a.fps)) + 192_000;
        // Una carpeta de red puede tardar mucho en contestar.
        let carpeta = a.carpeta.clone();
        let consulta = self.consulta.get() + 1;
        self.consulta.set(consulta);
        thread::spawn(move || {
            let libres = carpeta.ancestors().find(|p| p.exists()).and_then(motor::sys::free_space);
            en_ui(move |c| {
                if c.consulta.get() == consulta {
                    let texto = libres.map_or_else(SharedString::new, |l| formato::espacio(l, bits).into());
                    c.principal.global::<Estado>().set_espacio(texto);
                }
            });
        });
    }

    // ---- Área ----

    fn dibujar_area(self: &Rc<Self>) {
        if !self.en_reposo() || self.selector.borrow().is_some() {
            return;
        }
        let Some(pantalla) = self.area_elegida().map(|(s, _)| s).or_else(|| self.pantalla_elegida()) else { return };
        let Ok(selector) = auxiliar(SelectorArea::new) else { return };
        self.ocultar_principal();
        self.sincronizar_audio();
        let ventana = selector.window();
        ventana.set_position(PhysicalPosition::new(pantalla.position.0, pantalla.position.1));
        ventana.set_size(PhysicalSize::new(pantalla.size.0, pantalla.size.1));
        if selector.show().is_err() {
            self.mostrar_principal();
            return;
        }
        let g = selector.global::<Area>();
        let d = Rc::downgrade(self);
        g.on_cancelar(move || {
            if let Some(c) = d.upgrade() {
                c.cerrar_selector();
            }
        });
        let d = Rc::downgrade(self);
        g.on_aceptar({
            let pantalla = pantalla.clone();
            move || {
                if let Some(c) = d.upgrade() {
                    c.area_dibujada(&pantalla);
                }
            }
        });
        let d = Rc::downgrade(self);
        let primera = Cell::new(true);
        let acomodar = Rc::new(move || {
            let Some(c) = d.upgrade() else { return };
            if let Some(s) = &*c.selector.borrow() {
                let ventana = s.window();
                // Otra vez ya creada: al nacer en otro monitor, Windows puede haberla escalado.
                ventana.set_position(PhysicalPosition::new(pantalla.position.0, pantalla.position.1));
                ventana.set_size(PhysicalSize::new(pantalla.size.0, pantalla.size.1));
                let (g, escala) = (s.global::<Area>(), ventana.scale_factor());
                let antes = g.get_escala();
                g.set_escala(escala);
                if !primera.replace(false) {
                    // Los mismos píxeles de la pantalla, en la escala nueva.
                    let k = antes / escala;
                    g.set_px(g.get_px() * k);
                    g.set_py(g.get_py() * k);
                    g.set_ancho(g.get_ancho() * k);
                    g.set_alto(g.get_alto() * k);
                } else if let Some((_, r)) = c.area_elegida() {
                    g.set_px(r.x as f32 / escala);
                    g.set_py(r.y as f32 / escala);
                    g.set_ancho(r.width as f32 / escala);
                    g.set_alto(r.height as f32 / escala);
                    g.set_hay(true);
                }
                sistema::ocultar_en_capturas(ventana, true);
                sistema::al_frente(ventana);
            }
        });
        // También si cambia la escala: al pasar a un monitor con otra, o en la configuración de Windows.
        let otra_vez = acomodar.clone();
        selector.window().on_winit_window_event(move |_, evento| {
            if matches!(evento, WindowEvent::ScaleFactorChanged { .. }) {
                let acomodar = otra_vez.clone();
                Timer::single_shot(Duration::ZERO, move || acomodar());
            }
            EventResult::Propagate
        });
        *self.selector.borrow_mut() = Some(selector);
        Timer::single_shot(Duration::ZERO, move || acomodar());
    }

    fn area_dibujada(self: &Rc<Self>, pantalla: &Source) {
        let region = self.selector.borrow().as_ref().and_then(|s| {
            let (g, e) = (s.global::<Area>(), s.window().scale_factor());
            g.get_hay().then(|| area_en_pixeles([g.get_px(), g.get_py(), g.get_ancho(), g.get_alto()], e, pantalla.size)).flatten()
        });
        if let Some((x, y, ancho, alto)) = region {
            self.ajustes.borrow_mut().area = Some(ajustes::Area { pantalla: pantalla.stable_id.clone(), x, y, ancho, alto });
            self.guardar_ajustes();
        }
        self.cerrar_selector();
    }

    fn cerrar_selector(self: &Rc<Self>) {
        // Se suelta fuera de su propia retrollamada.
        let selector = self.selector.take();
        let d = Rc::downgrade(self);
        Timer::single_shot(Duration::ZERO, move || {
            if let Some(s) = selector {
                let _ = s.hide();
            }
            if let Some(c) = d.upgrade() {
                c.mostrar_principal();
            }
        });
    }

    // ---- Grabación ----

    fn poner_fase(&self, fase: Fase) {
        en_todas!(self, e => e.set_fase(fase));
        self.bandeja.set_grabando(matches!(fase, Fase::Grabando | Fase::Pausada));
        self.bandeja.set_pausada(fase == Fase::Pausada);
    }

    /// Empieza, o cancela lo que está a punto de empezar.
    fn grabar(self: &Rc<Self>) {
        match &mut *self.grabacion.borrow_mut() {
            Grabacion::Reposo => {}
            Grabacion::Preparando { cancelada } => {
                *cancelada = true;
                return;
            }
            g @ Grabacion::Cuenta { .. } => {
                *g = Grabacion::Reposo;
                self.segundero.stop();
                let d = Rc::downgrade(self);
                Timer::single_shot(Duration::ZERO, move || {
                    if let Some(c) = d.upgrade() {
                        c.volver(Vista::Inicio);
                    }
                });
                return;
            }
            Grabacion::Activa { .. } | Grabacion::Guardando => return,
        }
        if self.selector.borrow().is_some() {
            return;
        }
        let peticion = match self.peticion() {
            Ok(p) => p,
            Err(e) => {
                self.ir_a(Vista::Inicio);
                self.mostrar_principal();
                self.avisar(e, true);
                return;
            }
        };
        self.quitar_aviso();
        let monitor = self.monitor_actual().unwrap_or(0);
        en_todas!(self, e => e.set_tiempo("00:00".into()));
        let segundos = self.ajustes.borrow().cuenta_atras as i32;
        self.ocultar_principal();
        if segundos > 0 {
            en_todas!(self, e => e.set_cuenta(segundos));
            *self.grabacion.borrow_mut() = Grabacion::Cuenta { quedan: segundos, peticion: Box::new(peticion) };
            self.poner_fase(Fase::CuentaAtras);
            self.mostrar_barra(monitor);
            // Si la carpeta no vale, se dice ya y no al acabar la cuenta.
            let carpeta = self.ajustes.borrow().carpeta.clone();
            thread::spawn(move || {
                if let Err(e) = preparar_carpeta(&carpeta) {
                    en_ui(move |c| c.carpeta_mala(&carpeta, e));
                }
            });
            let d = Rc::downgrade(self);
            self.segundero.start(TimerMode::Repeated, Duration::from_secs(1), move || {
                if let Some(c) = d.upgrade() {
                    c.segundo_menos();
                }
            });
        } else {
            self.empezar(peticion);
            self.mostrar_barra(monitor);
        }
        self.sincronizar_audio();
    }

    fn peticion(&self) -> Result<RecordRequest, String> {
        let (fuente, region) = self.fuente_elegida()?;
        let a = self.ajustes.borrow();
        let hevc = a.codec == 1 && a.hardware && self.principal.global::<UiAjustes>().get_hevc_disponible();
        Ok(RecordRequest {
            source: fuente.id,
            region,
            fps: a.fps,
            resolution: resolucion(a.resolucion),
            quality: calidad(a.calidad),
            codec: if hevc { Codec::Hevc } else { Codec::H264 },
            hardware: a.hardware,
            cursor: a.cursor,
            separate_tracks: a.pistas_separadas,
            path: PathBuf::new(),
        })
    }

    fn carpeta_mala(self: &Rc<Self>, carpeta: &Path, error: String) {
        let actual = self.ajustes.borrow().carpeta == carpeta;
        if actual && matches!(*self.grabacion.borrow(), Grabacion::Cuenta { .. }) {
            self.segundero.stop();
            *self.grabacion.borrow_mut() = Grabacion::Reposo;
            self.volver(Vista::Inicio);
            self.avisar(error, true);
        }
    }

    fn segundo_menos(self: &Rc<Self>) {
        let peticion = match &mut *self.grabacion.borrow_mut() {
            Grabacion::Cuenta { quedan, peticion } => {
                *quedan -= 1;
                if *quedan > 0 {
                    let quedan = *quedan;
                    en_todas!(self, e => e.set_cuenta(quedan));
                    return;
                }
                peticion.clone()
            }
            _ => return,
        };
        self.segundero.stop();
        self.empezar(*peticion);
    }

    fn empezar(self: &Rc<Self>, mut peticion: RecordRequest) {
        *self.grabacion.borrow_mut() = Grabacion::Preparando { cancelada: false };
        self.poner_fase(Fase::Preparando);
        let carpeta = self.ajustes.borrow().carpeta.clone();
        let (mic, sistema) = self.configuracion_audio();
        let (source, region) = (peticion.source, peticion.region);
        self.ordenar(move |audio| {
            audio.set_mic(mic);
            audio.set_system(sistema);
            let al_acabar = Arc::new(|| en_ui(|c| c.acabo_sola()));
            let resultado = preparar_carpeta(&carpeta).and_then(|()| {
                // La hora del nombre es la de empezar de verdad, tras la cuenta atrás.
                peticion.path = formato::nombre_nuevo(&carpeta, sistema::ahora());
                Recorder::start(peticion, audio, al_acabar)
            });
            en_ui(move |c| c.empezada(resultado, source, region));
        });
    }

    fn empezada(self: &Rc<Self>, resultado: Result<Recorder, String>, source: SourceId, region: Option<Region>) {
        let cancelada = matches!(*self.grabacion.borrow(), Grabacion::Preparando { cancelada: true });
        match resultado {
            Ok(grabadora) if cancelada || self.saliendo.get() => {
                *self.grabacion.borrow_mut() = Grabacion::Guardando;
                self.ordenar(move |_| {
                    if let Ok(hecha) = grabadora.stop() {
                        let _ = std::fs::remove_file(hecha.path);
                    }
                    en_ui(|c| {
                        *c.grabacion.borrow_mut() = Grabacion::Reposo;
                        if c.saliendo.get() { c.salir() } else { c.volver(Vista::Inicio) }
                    });
                });
            }
            Ok(grabadora) => {
                let marco = match (source, region) {
                    (SourceId::Monitor(m), Some(r)) => motor::sys::RegionBorder::new(m, r),
                    _ => None,
                };
                *self.grabacion.borrow_mut() = Grabacion::Activa { grabadora: Box::new(grabadora), _marco: marco };
                self.poner_fase(Fase::Grabando);
                if !self.ajustes.borrow().mostrar_barra {
                    self.ocultar_barra();
                }
                self.poner_en_hora();
            }
            Err(e) => {
                *self.grabacion.borrow_mut() = Grabacion::Reposo;
                self.volver(Vista::Inicio);
                self.avisar(format!("No se pudo empezar a grabar: {e}"), true);
            }
        }
    }

    fn pausar(&self) {
        let pausada = match &*self.grabacion.borrow() {
            Grabacion::Activa { grabadora, .. } => {
                let pausar = self.principal.global::<Estado>().get_fase() != Fase::Pausada;
                grabadora.set_paused(pausar);
                pausar
            }
            _ => return,
        };
        self.poner_fase(if pausada { Fase::Pausada } else { Fase::Grabando });
    }

    /// Aviso del motor. Si llega antes que la propia grabación, no es una cancelación: ya activa,
    /// el siguiente latido ve que ha terminado y la guarda.
    fn acabo_sola(self: &Rc<Self>) {
        if matches!(*self.grabacion.borrow(), Grabacion::Activa { .. }) {
            self.finalizar();
        }
    }

    fn finalizar(self: &Rc<Self>) {
        if matches!(*self.grabacion.borrow(), Grabacion::Cuenta { .. } | Grabacion::Preparando { .. }) {
            self.grabar();
            return;
        }
        let anterior = {
            let mut g = self.grabacion.borrow_mut();
            if !matches!(*g, Grabacion::Activa { .. }) {
                return;
            }
            std::mem::replace(&mut *g, Grabacion::Guardando)
        };
        let Grabacion::Activa { grabadora, _marco } = anterior else { return };
        drop(_marco);
        self.poner_fase(Fase::Guardando);
        let motivo = grabadora.status().ended;
        self.ordenar(move |_| {
            let resultado = grabadora.stop();
            let miniatura = resultado.as_ref().ok().and_then(|f| miniaturas::de_video(&f.path, MINIATURA));
            en_ui(move |c| c.guardada(resultado, motivo, miniatura));
        });
    }

    fn guardada(self: &Rc<Self>, resultado: Result<motor::Finished, String>, motivo: Option<String>, miniatura: Option<miniaturas::Imagen>) {
        *self.grabacion.borrow_mut() = Grabacion::Reposo;
        if self.saliendo.get() {
            self.salir();
            return;
        }
        match resultado {
            Ok(f) => {
                let aviso = motivo.or(f.warning).unwrap_or_default();
                self.principal.global::<Estado>().set_resultado(Resultado {
                    nombre: nombre_de(&f.path).into(),
                    carpeta: f.path.parent().unwrap_or(Path::new("")).display().to_string().into(),
                    duracion: formato::tiempo(f.duration).into(),
                    tamano: formato::tamano(f.bytes).into(),
                    video: format!("{}×{}", f.size.0, f.size.1).into(),
                    con_miniatura: miniatura.is_some(),
                    miniatura: miniatura.as_ref().map(a_imagen).unwrap_or_default(),
                    aviso: aviso.into(),
                });
                *self.ultimo.borrow_mut() = Some(f.path);
                self.volver(Vista::Fin);
            }
            Err(e) => {
                self.volver(Vista::Inicio);
                self.avisar(format!("La grabación no se guardó bien: {e}"), true);
            }
        }
    }

    /// De la barra a la ventana, sin nada en marcha.
    fn volver(self: &Rc<Self>, vista: Vista) {
        if self.saliendo.get() {
            self.salir();
            return;
        }
        self.ocultar_barra();
        self.poner_fase(Fase::Reposo);
        // Un micro silenciado que se olvida arruina la siguiente grabación.
        self.fijar_silencio(false);
        self.principal.global::<Estado>().set_vista(vista);
        self.guardar_ajustes();
        self.mostrar_principal();
    }

    pub fn salir(self: &Rc<Self>) {
        let primera = !self.saliendo.replace(true);
        // Quien la abra mientras se guarda el vídeo obtiene una ventana nueva.
        motor::sys::stop_show_requests();
        if self.en_reposo() && !self.ocupado.get() {
            self.recordar_posicion();
            let _ = slint::quit_event_loop();
            return;
        }
        if primera {
            // Un disco que no contesta no la deja abierta para siempre: lo grabado se recupera al volver a abrirla.
            Timer::single_shot(PLAZO_SALIDA, || {
                let _ = slint::quit_event_loop();
            });
        }
        self.finalizar();
    }

    // ---- Resultado ----

    /// El último vídeo, si no se está renombrando o borrando.
    fn ultimo_libre(self: &Rc<Self>) -> Option<PathBuf> {
        if self.ocupado.get() {
            self.avisar("Un momento: aún se está moviendo el archivo", false);
            return None;
        }
        self.ultimo.borrow().clone()
    }

    fn con_ultimo(self: &Rc<Self>, hacer: fn(&Path)) {
        let Some(ruta) = self.ultimo_libre() else { return };
        thread::spawn(move || {
            if ruta.exists() {
                hacer(&ruta);
            } else {
                en_ui(|c| c.avisar("El vídeo ya no está donde se guardó", true));
            }
        });
    }

    fn copiar(self: &Rc<Self>) {
        let Some(ruta) = self.ultimo_libre() else { return };
        match sistema::copiar_archivo(&ruta) {
            Ok(()) => self.avisar("Vídeo copiado: pégalo donde quieras", false),
            Err(e) => self.avisar(e, true),
        }
    }

    /// Mueve el archivo `ruta` fuera de la interfaz y, al acabar, pasa el resultado si sigue siendo el último.
    fn mover<T: Send + 'static>(
        self: &Rc<Self>,
        ruta: PathBuf,
        orden: impl FnOnce(&Path) -> Result<T, String> + Send + 'static,
        luego: impl FnOnce(&Rc<Self>, Result<T, String>) + Send + 'static,
    ) {
        self.ocupado.set(true);
        thread::spawn(move || {
            let hecho = orden(&ruta);
            en_ui(move |c| {
                c.ocupado.set(false);
                if c.saliendo.get() {
                    c.salir();
                } else if c.ultimo.borrow().as_ref() == Some(&ruta) {
                    luego(c, hecho);
                }
            });
        });
    }

    fn renombrar(self: &Rc<Self>, nombre: &str) {
        let Some(ruta) = self.ultimo_libre() else { return };
        let nombre = nombre.to_owned();
        self.mover(ruta, move |r| formato::renombrar(r, &nombre), |c, hecho| {
            match hecho {
                Ok(nueva) => *c.ultimo.borrow_mut() = Some(nueva),
                Err(error) => c.avisar(error, true),
            }
            // También si falla: el campo vuelve a enseñar el nombre de verdad.
            let e = c.principal.global::<Estado>();
            let mut r = e.get_resultado();
            r.nombre = c.ultimo.borrow().as_deref().map(nombre_de).unwrap_or_default().into();
            e.set_resultado(r);
        });
    }

    fn descartar(self: &Rc<Self>) {
        let Some(ruta) = self.ultimo_libre() else { return };
        self.mover(ruta, sistema::a_la_papelera, |c, hecho| match hecho {
            Ok(()) => {
                c.ultimo.take();
                if c.principal.global::<Estado>().get_vista() == Vista::Fin {
                    c.ir_a(Vista::Inicio);
                }
                c.avisar("Grabación en la papelera", false);
            }
            Err(e) => c.avisar(e, true),
        });
    }

    // ---- Ajustes ----

    fn guardar_ajustes(self: &Rc<Self>) {
        let error = self.guardador.borrow().as_ref().and_then(|g| {
            g.guardar(self.ajustes.borrow().clone());
            g.ultimo_error()
        });
        if let Some(e) = error {
            self.avisar(e, true);
        }
    }

    fn ajustes_a_ui(&self) {
        let a = self.ajustes.borrow();
        let u = self.principal.global::<UiAjustes>();
        u.set_resolucion(a.resolucion as i32);
        u.set_fps(a.fps as i32);
        u.set_calidad(a.calidad as i32);
        u.set_codec(a.codec as i32);
        u.set_hardware(a.hardware);
        u.set_cursor(a.cursor);
        u.set_cuenta_atras(a.cuenta_atras as i32);
        u.set_mic(a.mic);
        u.set_sistema(a.sistema);
        u.set_volumen_mic(a.volumen_mic);
        u.set_volumen_sistema(a.volumen_sistema);
        u.set_reducir_ruido(a.reducir_ruido);
        u.set_pistas_separadas(a.pistas_separadas);
        u.set_carpeta(a.carpeta.display().to_string().into());
        u.set_tema(a.tema as i32);
        u.set_mostrar_barra(a.mostrar_barra);
        self.barra.global::<UiAjustes>().set_mic(a.mic);
        self.principal.global::<Fuentes>().set_tipo(match a.tipo_fuente {
            1 => TipoFuente::Ventana,
            2 => TipoFuente::Area,
            _ => TipoFuente::Pantalla,
        });
    }

    fn ajustes_de_ui(self: &Rc<Self>) {
        {
            let u = self.principal.global::<UiAjustes>();
            let mut a = self.ajustes.borrow_mut();
            a.resolucion = u.get_resolucion() as u32;
            a.fps = u.get_fps() as u32;
            a.calidad = u.get_calidad() as u32;
            a.codec = u.get_codec() as u32;
            a.hardware = u.get_hardware();
            a.cursor = u.get_cursor();
            a.cuenta_atras = u.get_cuenta_atras() as u32;
            a.mic = u.get_mic();
            a.sistema = u.get_sistema();
            a.volumen_mic = u.get_volumen_mic();
            a.volumen_sistema = u.get_volumen_sistema();
            a.reducir_ruido = u.get_reducir_ruido();
            a.pistas_separadas = u.get_pistas_separadas();
            a.tema = u.get_tema() as u32;
            a.mostrar_barra = u.get_mostrar_barra();
            let id = |lista: &[motor::AudioDevice], i: i32| usize::try_from(i - 1).ok().and_then(|i| lista.get(i)).map(|d| d.id.clone());
            a.microfono = id(&self.microfonos.borrow(), u.get_microfono());
            a.salida = id(&self.salidas.borrow(), u.get_salida());
            self.barra.global::<UiAjustes>().set_mic(a.mic);
            if !a.mic {
                self.fijar_silencio(false);
            }
        }
        self.aplicar_tema();
        self.resumir();
        self.sincronizar_audio();
        self.guardar_ajustes();
    }

    fn elegir_carpeta(self: &Rc<Self>) {
        let actual = self.ajustes.borrow().carpeta.clone();
        let dialogo = rfd::AsyncFileDialog::new()
            .set_title("Dónde guardar las grabaciones")
            .set_directory(actual)
            .set_parent(&self.principal.window().window_handle());
        let d = Rc::downgrade(self);
        let elegir = dialogo.pick_folder();
        let _ = slint::spawn_local(async move {
            if let (Some(carpeta), Some(c)) = (elegir.await, d.upgrade()) {
                c.ajustes.borrow_mut().carpeta = carpeta.path().to_owned();
                c.principal.global::<UiAjustes>().set_carpeta(carpeta.path().display().to_string().into());
                c.resumir();
                c.guardar_ajustes();
            }
        });
    }

    fn abrir_carpeta(self: &Rc<Self>) {
        let carpeta = self.ajustes.borrow().carpeta.clone();
        thread::spawn(move || {
            if std::fs::create_dir_all(&carpeta).is_ok() {
                motor::sys::open_file(&carpeta);
            }
        });
    }

    // ---- Atajos ----

    fn registrar_atajos(&self) {
        let textos = self.ajustes.borrow().atajos.en_orden();
        let combinaciones: Vec<_> = textos.iter().map(|t| t.as_deref().and_then(|t| t.parse::<Combinacion>().ok())).collect();
        let errores = self.atajos.borrow().as_ref().map(|a| a.poner(&combinaciones)).unwrap_or_default();
        let filas: Vec<Atajo> = ACCIONES
            .iter()
            .enumerate()
            .map(|(i, accion)| Atajo {
                accion: (*accion).into(),
                teclas: combinaciones.get(i).and_then(|c| c.as_ref()).map(|c| c.to_string()).unwrap_or_default().into(),
                error: (errores.get(i).cloned().flatten())
                    .or_else(|| combinaciones.get(i)?.as_ref()?.aviso())
                    .unwrap_or_default()
                    .into(),
            })
            .collect();
        self.principal.global::<UiAjustes>().set_atajos(ModelRc::new(VecModel::from(filas)));
    }

    fn escuchar_atajo(&self, fila: i32) {
        if let Some(a) = &*self.atajos.borrow() {
            if fila >= 0 {
                a.suspender();
            } else {
                a.reanudar();
            }
        }
        self.principal.global::<UiAjustes>().set_atajo_escuchando(fila);
    }

    fn tecla_atajo(self: &Rc<Self>, texto: &str, ctrl: bool, alt: bool, mayus: bool, win: bool) {
        let fila = self.principal.global::<UiAjustes>().get_atajo_escuchando();
        match Combinacion::de_tecla(texto, ctrl, alt, mayus, win) {
            Ok(c) => self.poner_atajo(fila, Some(c.to_string())),
            Err(e) => self.avisar(e, true),
        }
    }

    fn poner_atajo(self: &Rc<Self>, fila: i32, teclas: Option<String>) {
        let Ok(fila) = usize::try_from(fila) else { return };
        self.ajustes.borrow_mut().atajos.poner(fila, teclas);
        self.escuchar_atajo(-1);
        self.registrar_atajos();
        self.guardar_ajustes();
    }

    fn restaurar_atajos(self: &Rc<Self>) {
        self.ajustes.borrow_mut().atajos = Default::default();
        self.escuchar_atajo(-1);
        self.registrar_atajos();
        self.guardar_ajustes();
    }
}

impl ajustes::Atajos {
    fn en_orden_mut(&mut self) -> [&mut Option<String>; 5] {
        [&mut self.grabar, &mut self.pausar, &mut self.finalizar, &mut self.barra, &mut self.silenciar]
    }

    /// En el orden de [`ACCIONES`].
    fn en_orden(&self) -> [Option<String>; 5] {
        self.clone().en_orden_mut().map(|a| a.take())
    }

    fn poner(&mut self, fila: usize, teclas: Option<String>) {
        if let Some(a) = self.en_orden_mut().into_iter().nth(fila) {
            *a = teclas;
        }
    }
}

fn resolucion(i: u32) -> Resolution {
    match i {
        1 => Resolution::P1440,
        2 => Resolution::P1080,
        3 => Resolution::P720,
        _ => Resolution::Native,
    }
}

fn calidad(i: u32) -> Quality {
    match i {
        0 => Quality::Medium,
        2 => Quality::Max,
        _ => Quality::High,
    }
}

fn nombre_de(ruta: &Path) -> String {
    ruta.file_stem().unwrap_or_default().to_string_lossy().into_owned()
}

fn a_imagen(i: &miniaturas::Imagen) -> Image {
    Image::from_rgba8(slint::SharedPixelBuffer::clone_from_slice(&i.rgba, i.ancho, i.alto))
}

/// «Pantalla 1 (1920×1080) DELL(HDMI)» sin la resolución, que ya va en el detalle.
fn nombre_corto(s: &Source) -> String {
    let medida = format!(" ({}×{})", s.size.0, s.size.1);
    if !matches!(s.id, SourceId::Monitor(_)) || !s.name.contains(&medida) {
        return s.name.clone();
    }
    let (numero, modelo) = s.name.split_once(&medida).unwrap_or((&s.name, ""));
    let modelo = modelo.split('(').next().unwrap_or("").replace('_', " ");
    if modelo.trim().is_empty() { numero.into() } else { format!("{numero} · {}", modelo.trim()) }
}

/// Pico lineal a posición del medidor: 60 dB de recorrido, en 40 pasos para que el silencio y los
/// cambios que no se ven no redibujen nada.
fn nivel(pico: f32) -> f32 {
    let db = 20.0 * pico.max(1e-6).log10();
    ((db + 60.0) / 60.0 * 40.0).round().clamp(0.0, 40.0) / 40.0
}

/// Puede tardar (una carpeta de red): nunca desde la interfaz.
fn preparar_carpeta(carpeta: &Path) -> Result<(), String> {
    std::fs::create_dir_all(carpeta).map_err(|e| format!("No se puede usar la carpeta «{}»: {e}", carpeta.display()))?;
    if motor::sys::free_space(carpeta).is_some_and(|l| l < ESPACIO_MINIMO) {
        return Err("Queda muy poco espacio en el disco. Libera algo o elige otra carpeta".into());
    }
    Ok(())
}

/// Del rectángulo dibujado (píxeles lógicos) al área grabada: física, par y dentro del monitor.
fn area_en_pixeles([x, y, w, h]: [f32; 4], escala: f32, (ancho, alto): (u32, u32)) -> Option<(u32, u32, u32, u32)> {
    let fisico = |v: f32, tope: u32| ((v * escala).round().max(0.0) as u32).min(tope);
    let (x1, y1) = (fisico(x, ancho), fisico(y, alto));
    let (x2, y2) = (fisico(x + w, ancho), fisico(y + h, alto));
    let (w, h) = (x2.saturating_sub(x1) & !1, y2.saturating_sub(y1) & !1);
    (w >= 64 && h >= 64).then_some((x1, y1, w, h))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn el_medidor_va_de_silencio_a_tope() {
        assert_eq!(nivel(0.0), 0.0);
        assert_eq!(nivel(1.0), 1.0);
        assert!((nivel(0.1) - 0.667).abs() < 0.02);
        assert_eq!(nivel(5.0), 1.0);
    }

    #[test]
    fn el_area_es_par_y_no_se_sale() {
        assert_eq!(area_en_pixeles([10.0, 10.0, 101.0, 99.0], 1.0, (1920, 1080)), Some((10, 10, 100, 98)));
        assert_eq!(area_en_pixeles([100.0, 50.0, 200.0, 100.0], 1.5, (3840, 2160)), Some((150, 75, 300, 150)));
        assert_eq!(area_en_pixeles([1800.0, 1000.0, 500.0, 500.0], 1.0, (1920, 1080)), Some((1800, 1000, 120, 80)));
        assert_eq!(area_en_pixeles([-20.0, -20.0, 120.0, 120.0], 1.0, (1920, 1080)), Some((0, 0, 100, 100)));
        assert_eq!(area_en_pixeles([10.0, 10.0, 30.0, 300.0], 1.0, (1920, 1080)), None);
    }
}
