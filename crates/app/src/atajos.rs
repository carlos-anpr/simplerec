//! Atajos globales de teclado: `Combinacion` (análisis, texto canónico y
//! captura desde teclas) y `Atajos` (registro con `RegisterHotKey` en un hilo
//! propio con cola de mensajes).

use std::collections::{HashSet, VecDeque};
use std::fmt;
use std::str::FromStr;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyboardLayout, HOT_KEY_MODIFIERS, HKL, MAPVK_VK_TO_VSC, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT,
    MOD_SHIFT, MOD_WIN, MapVirtualKeyW, RegisterHotKey, ToUnicodeEx, UnregisterHotKey, VK_CONTROL,
    VK_LCONTROL, VK_MENU, VK_RMENU, VK_SHIFT, VkKeyScanExW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetMessageW, MSG, PM_NOREMOVE, PeekMessageW, PostThreadMessageW, WM_APP, WM_HOTKEY, WM_QUIT,
};

const WM_TRABAJO: u32 = WM_APP + 1;

/// Tecla principal de un atajo. Las variantes `Tab`, `Esc`, `Intro` y
/// `Retroceso` existen para reconocer las combinaciones reservadas y dar un
/// error claro; no se pueden usar como atajo normal.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Tecla {
    Letra(u8),
    Digito(u8),
    Funcion(u8),
    Arriba,
    Abajo,
    Izquierda,
    Derecha,
    Inicio,
    Fin,
    RePag,
    AvPag,
    Insert,
    Supr,
    Espacio,
    Pausa,
    ImprPant,
    Num(u8),
    NumSumar,
    NumRestar,
    NumMultiplicar,
    NumDividir,
    NumDecimal,
    Tab,
    Esc,
    Intro,
    Retroceso,
}

impl Tecla {
    fn analizar(clave: &str) -> Option<Tecla> {
        let normalizada = normalizar(clave);
        if normalizada.is_empty() {
            return None;
        }
        let mut caracteres = normalizada.chars();
        let primero = caracteres.next()?;
        if caracteres.next().is_none() {
            if primero.is_ascii_lowercase() {
                return Some(Tecla::Letra(primero as u8 - b'a'));
            }
            if primero.is_ascii_digit() {
                return Some(Tecla::Digito(primero as u8 - b'0'));
            }
        }
        if let Some(resto) = normalizada.strip_prefix('f')
            && !resto.is_empty()
            && resto.len() <= 2
            && resto.bytes().all(|b| b.is_ascii_digit())
            && let Ok(numero) = resto.parse::<u8>()
            && (1..=24).contains(&numero)
        {
            return Some(Tecla::Funcion(numero));
        }
        if let Some(resto) = normalizada.strip_prefix("num") {
            if resto.len() == 1 && resto.as_bytes()[0].is_ascii_digit() {
                return Some(Tecla::Num(resto.as_bytes()[0] - b'0'));
            }
            return match resto {
                "+" | "mas" | "sumar" | "suma" => Some(Tecla::NumSumar),
                "-" | "menos" | "restar" | "resta" => Some(Tecla::NumRestar),
                "*" | "mult" | "multiplicar" | "por" | "asterisco" => Some(Tecla::NumMultiplicar),
                "/" | "div" | "dividir" | "division" => Some(Tecla::NumDividir),
                "." | "," | "decimal" | "punto" | "coma" => Some(Tecla::NumDecimal),
                _ => None,
            };
        }
        let tecla = match normalizada.as_str() {
            "arriba" | "flechaarriba" | "up" => Tecla::Arriba,
            "abajo" | "flechaabajo" | "down" => Tecla::Abajo,
            "izquierda" | "flechaizquierda" | "left" => Tecla::Izquierda,
            "derecha" | "flecaderecha" | "right" => Tecla::Derecha,
            "inicio" | "home" => Tecla::Inicio,
            "fin" | "end" => Tecla::Fin,
            "repag" | "repg" | "pageup" | "pgup" => Tecla::RePag,
            "avpag" | "avpg" | "pagedown" | "pgdn" => Tecla::AvPag,
            "insert" | "insertar" | "ins" => Tecla::Insert,
            "supr" | "suprimir" | "delete" | "del" => Tecla::Supr,
            "espacio" | "space" => Tecla::Espacio,
            "pausa" | "pause" | "break" => Tecla::Pausa,
            "imprpant" | "imprpantalla" | "imprimirpantalla" | "printscreen" | "prtsc"
            | "prtscn" => Tecla::ImprPant,
            "tab" | "tabulador" => Tecla::Tab,
            "esc" | "escape" => Tecla::Esc,
            "intro" | "enter" | "return" => Tecla::Intro,
            "retroceso" | "backspace" => Tecla::Retroceso,
            _ => return None,
        };
        Some(tecla)
    }

    fn nombre(&self) -> String {
        match self {
            Tecla::Letra(n) => ((b'A' + n) as char).to_string(),
            Tecla::Digito(n) => ((b'0' + n) as char).to_string(),
            Tecla::Funcion(n) => format!("F{n}"),
            Tecla::Arriba => "Arriba".to_string(),
            Tecla::Abajo => "Abajo".to_string(),
            Tecla::Izquierda => "Izquierda".to_string(),
            Tecla::Derecha => "Derecha".to_string(),
            Tecla::Inicio => "Inicio".to_string(),
            Tecla::Fin => "Fin".to_string(),
            Tecla::RePag => "RePág".to_string(),
            Tecla::AvPag => "AvPág".to_string(),
            Tecla::Insert => "Insert".to_string(),
            Tecla::Supr => "Supr".to_string(),
            Tecla::Espacio => "Espacio".to_string(),
            Tecla::Pausa => "Pausa".to_string(),
            Tecla::ImprPant => "ImprPant".to_string(),
            Tecla::Num(n) => format!("Num{n}"),
            Tecla::NumSumar => "Num+".to_string(),
            Tecla::NumRestar => "Num-".to_string(),
            Tecla::NumMultiplicar => "Num*".to_string(),
            Tecla::NumDividir => "Num/".to_string(),
            Tecla::NumDecimal => "Num.".to_string(),
            Tecla::Tab => "Tab".to_string(),
            Tecla::Esc => "Esc".to_string(),
            Tecla::Intro => "Intro".to_string(),
            Tecla::Retroceso => "Retroceso".to_string(),
        }
    }

    fn vk(&self) -> u32 {
        match self {
            Tecla::Letra(n) => 0x41 + u32::from(*n),
            Tecla::Digito(n) => 0x30 + u32::from(*n),
            Tecla::Funcion(n) => 0x70 + u32::from(*n) - 1,
            Tecla::Arriba => 0x26,
            Tecla::Abajo => 0x28,
            Tecla::Izquierda => 0x25,
            Tecla::Derecha => 0x27,
            Tecla::Inicio => 0x24,
            Tecla::Fin => 0x23,
            Tecla::RePag => 0x21,
            Tecla::AvPag => 0x22,
            Tecla::Insert => 0x2D,
            Tecla::Supr => 0x2E,
            Tecla::Espacio => 0x20,
            Tecla::Pausa => 0x13,
            Tecla::ImprPant => 0x2C,
            Tecla::Num(n) => 0x60 + u32::from(*n),
            Tecla::NumMultiplicar => 0x6A,
            Tecla::NumSumar => 0x6B,
            Tecla::NumRestar => 0x6D,
            Tecla::NumDecimal => 0x6E,
            Tecla::NumDividir => 0x6F,
            Tecla::Tab => 0x09,
            Tecla::Esc => 0x1B,
            Tecla::Intro => 0x0D,
            Tecla::Retroceso => 0x08,
        }
    }

    fn desde_vk(vk: u8) -> Option<Tecla> {
        let tecla = match vk {
            0x30..=0x39 => Tecla::Digito(vk - 0x30),
            0x41..=0x5A => Tecla::Letra(vk - 0x41),
            0x70..=0x87 => Tecla::Funcion(vk - 0x70 + 1),
            0x60..=0x69 => Tecla::Num(vk - 0x60),
            0x6A => Tecla::NumMultiplicar,
            0x6B => Tecla::NumSumar,
            0x6D => Tecla::NumRestar,
            0x6E => Tecla::NumDecimal,
            0x6F => Tecla::NumDividir,
            0x25 => Tecla::Izquierda,
            0x26 => Tecla::Arriba,
            0x27 => Tecla::Derecha,
            0x28 => Tecla::Abajo,
            0x24 => Tecla::Inicio,
            0x23 => Tecla::Fin,
            0x21 => Tecla::RePag,
            0x22 => Tecla::AvPag,
            0x2D => Tecla::Insert,
            0x2E => Tecla::Supr,
            0x20 => Tecla::Espacio,
            0x13 => Tecla::Pausa,
            0x2C => Tecla::ImprPant,
            0x09 => Tecla::Tab,
            0x1B => Tecla::Esc,
            0x0D => Tecla::Intro,
            0x08 => Tecla::Retroceso,
            _ => return None,
        };
        Some(tecla)
    }

    fn permitida(&self) -> bool {
        !matches!(
            self,
            Tecla::Tab | Tecla::Esc | Tecla::Intro | Tecla::Retroceso
        )
    }

    fn sin_modificador_ok(&self) -> bool {
        matches!(self, Tecla::Funcion(_) | Tecla::Pausa | Tecla::ImprPant)
    }

    fn es_letra(&self) -> bool {
        matches!(self, Tecla::Letra(_))
    }
}

/// Minúsculas, sin tildes y sin espacios, para aceptar variantes al escribir.
fn normalizar(texto: &str) -> String {
    let mut salida = String::new();
    for caracter in texto.trim().chars() {
        if caracter.is_whitespace() {
            continue;
        }
        let bajo = caracter.to_lowercase().next().unwrap_or(caracter);
        let sin_tilde = match bajo {
            'á' => 'a',
            'é' => 'e',
            'í' => 'i',
            'ó' => 'o',
            'ú' | 'ü' => 'u',
            otro => otro,
        };
        salida.push(sin_tilde);
    }
    salida
}

/// 0 = Ctrl, 1 = Alt, 2 = Mayús, 3 = Win.
fn modificador(token: &str) -> Option<u8> {
    match normalizar(token).as_str() {
        "ctrl" | "control" => Some(0),
        "alt" => Some(1),
        "mayus" | "shift" => Some(2),
        "win" | "windows" => Some(3),
        _ => None,
    }
}

/// Combinación de teclas válida como atajo global.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Combinacion {
    ctrl: bool,
    alt: bool,
    mayus: bool,
    win: bool,
    tecla: Tecla,
}

impl Combinacion {
    /// Analiza un texto como «Ctrl+Alt+R», «Mayús+F9» o «Win+F9».
    pub fn analizar(texto: &str) -> Result<Combinacion, String> {
        let texto = texto.trim();
        if texto.is_empty() {
            return Err("Escribe una combinación, por ejemplo Ctrl+Alt+R".to_string());
        }
        let mut partes: Vec<String> = texto
            .split('+')
            .map(|parte| parte.trim().to_string())
            .collect();
        // «Num+» deja una parte vacía al final; si la anterior no es un
        // modificador, ese + es la tecla.
        if partes.len() > 1 && partes.last().is_some_and(|parte| parte.is_empty()) {
            let anterior_modificador = partes.len() > 1
                && partes
                    .get(partes.len() - 2)
                    .and_then(|parte| modificador(parte))
                    .is_some();
            partes.pop();
            if !anterior_modificador
                && let Some(ultima) = partes.last_mut()
            {
                ultima.push('+');
            }
        }
        let (mut ctrl, mut alt, mut mayus, mut win) = (false, false, false, false);
        let mut indice = 0;
        while indice < partes.len() {
            match modificador(&partes[indice]) {
                Some(0) => ctrl = true,
                Some(1) => alt = true,
                Some(2) => mayus = true,
                Some(3) => win = true,
                _ => break,
            }
            indice += 1;
        }
        if indice >= partes.len() {
            return Err("Falta la tecla del atajo".to_string());
        }
        let texto_tecla = partes[indice..].join("+");
        let Some(tecla) = Tecla::analizar(&texto_tecla) else {
            return Err(format!("No reconozco la tecla «{texto_tecla}»"));
        };
        let combinacion = Combinacion {
            ctrl,
            alt,
            mayus,
            win,
            tecla,
        };
        combinacion.validar()?;
        Ok(combinacion)
    }

    /// Texto canónico, por ejemplo «Ctrl+Alt+R».
    pub fn texto(&self) -> String {
        let mut partes: Vec<String> = Vec::new();
        if self.ctrl {
            partes.push("Ctrl".to_string());
        }
        if self.alt {
            partes.push("Alt".to_string());
        }
        if self.mayus {
            partes.push("Mayús".to_string());
        }
        if self.win {
            partes.push("Win".to_string());
        }
        partes.push(self.tecla.nombre());
        partes.join("+")
    }

    /// Aviso (no bloquea) si con AltGr la combinación escribe un carácter en
    /// la distribución actual.
    pub fn aviso(&self) -> Option<String> {
        if !self.ctrl || !self.alt || self.win {
            return None;
        }
        let hkl = unsafe { GetKeyboardLayout(0) };
        let caracter = caracter_con_altgr(self.tecla.vk(), self.mayus, hkl)?;
        Some(format!(
            "Aviso: {} escribe «{}» con AltGr en esta distribución",
            self.texto(),
            caracter
        ))
    }

    /// Construye la combinación a partir de `KeyEvent.text` de Slint y los
    /// modificadores pulsados.
    pub fn de_tecla(
        texto: &str,
        ctrl: bool,
        alt: bool,
        mayus: bool,
        win: bool,
    ) -> Result<Combinacion, String> {
        let mut caracteres = texto.chars();
        let Some(caracter) = caracteres.next() else {
            return Err("Pulsa una tecla válida para el atajo".to_string());
        };
        if caracteres.next().is_some() {
            return Err("Esa tecla no se puede usar en un atajo".to_string());
        }
        let tecla = tecla_de_caracter(caracter, ctrl, alt, mayus)?;
        let combinacion = Combinacion {
            ctrl,
            alt,
            mayus,
            win,
            tecla,
        };
        combinacion.validar()?;
        Ok(combinacion)
    }

    fn validar(&self) -> Result<(), String> {
        if self.es_reservada() {
            return Err(format!("{} está reservada por Windows", self.texto()));
        }
        if !self.tecla.permitida() {
            return Err(format!(
                "La tecla {} no se puede usar en un atajo",
                self.tecla.nombre()
            ));
        }
        if !self.ctrl && !self.alt && !self.win && !self.tecla.sin_modificador_ok() {
            if self.mayus && self.tecla.es_letra() {
                return Err("Mayús + una letra sola no vale; añade Ctrl, Alt o Win".to_string());
            }
            return Err("Falta un modificador: añade Ctrl, Alt o Win".to_string());
        }
        Ok(())
    }

    fn es_reservada(&self) -> bool {
        let exacta = |ctrl: bool, alt: bool, mayus: bool, win: bool| {
            self.ctrl == ctrl && self.alt == alt && self.mayus == mayus && self.win == win
        };
        match self.tecla {
            Tecla::Funcion(4) => exacta(false, true, false, false),
            Tecla::Tab => {
                exacta(false, true, false, false)
                    || exacta(false, true, true, false)
                    || exacta(true, true, false, false)
                    || self.win
            }
            Tecla::Esc => {
                exacta(false, true, false, false)
                    || exacta(true, false, false, false)
                    || exacta(true, false, true, false)
            }
            Tecla::Espacio => exacta(false, true, false, false) || self.win,
            Tecla::Supr => exacta(true, true, false, false),
            // El shell reserva Win con letras, dígitos y flechas (Win+L, Win+D,
            // Win+E, Win+R…); Win+F1-F24 y el teclado numérico sí se pueden pedir.
            Tecla::Letra(_)
            | Tecla::Digito(_)
            | Tecla::Arriba
            | Tecla::Abajo
            | Tecla::Izquierda
            | Tecla::Derecha => self.win,
            _ => false,
        }
    }
}

impl fmt::Display for Combinacion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.texto())
    }
}

impl FromStr for Combinacion {
    type Err = String;

    fn from_str(texto: &str) -> Result<Self, Self::Err> {
        Self::analizar(texto)
    }
}

/// Códigos privados de `KeyEvent.text` que Slint usa para teclas especiales
/// (tabla de `i-slint-common/key_codes.rs`), más los caracteres de control de
/// Retroceso, Tab, Intro y Esc.
fn tecla_especial(caracter: char) -> Option<Tecla> {
    let tecla = match caracter {
        '\u{0008}' => Tecla::Retroceso,
        '\u{0009}' => Tecla::Tab,
        '\u{000a}' => Tecla::Intro,
        '\u{001b}' => Tecla::Esc,
        '\u{007f}' => Tecla::Supr,
        '\u{F700}' => Tecla::Arriba,
        '\u{F701}' => Tecla::Abajo,
        '\u{F702}' => Tecla::Izquierda,
        '\u{F703}' => Tecla::Derecha,
        '\u{F704}'..='\u{F71B}' => {
            Tecla::Funcion((caracter as u32 - 0xF704 + 1) as u8)
        }
        '\u{F727}' => Tecla::Insert,
        '\u{F729}' => Tecla::Inicio,
        '\u{F72B}' => Tecla::Fin,
        '\u{F72C}' => Tecla::RePag,
        '\u{F72D}' => Tecla::AvPag,
        '\u{F730}' => Tecla::Pausa,
        '\u{F731}' => Tecla::ImprPant,
        _ => return None,
    };
    Some(tecla)
}

/// Carácter que escribe una tecla con AltGr (Ctrl+Alt) en la distribución
/// `hkl`; `None` si no escribe ninguno o es de control/espacio.
fn caracter_con_altgr(vk: u32, mayus: bool, hkl: HKL) -> Option<char> {
    let scan = unsafe { MapVirtualKeyW(vk, MAPVK_VK_TO_VSC) };
    let mut estado = [0u8; 256];
    estado[usize::from(VK_CONTROL.0)] = 0x80;
    estado[usize::from(VK_LCONTROL.0)] = 0x80;
    estado[usize::from(VK_MENU.0)] = 0x80;
    estado[usize::from(VK_RMENU.0)] = 0x80;
    if mayus {
        estado[usize::from(VK_SHIFT.0)] = 0x80;
    }
    let mut bufer = [0u16; 8];
    // 0x4: no tocar el estado del teclado (teclas muertas, etc.).
    let cantidad = unsafe { ToUnicodeEx(vk, scan, &estado, &mut bufer, 0x4, Some(hkl)) };
    let caracter = if cantidad > 0 {
        let mut unidades = bufer[..cantidad as usize].iter().copied();
        char::decode_utf16(unidades.by_ref()).next()?.ok()?
    } else if cantidad < 0 && bufer[0] != 0 {
        char::from_u32(u32::from(bufer[0]))?
    } else {
        return None;
    };
    if caracter.is_control() || caracter.is_whitespace() {
        None
    } else {
        Some(caracter)
    }
}

/// Busca la tecla física que escribe `caracter` con AltGr en `hkl`. Se
/// prefieren las letras para que, en español, AltGr+E dé la tecla E y no la 5.
fn tecla_que_escribe_altgr(caracter: char, mayus: bool, hkl: HKL) -> Option<Tecla> {
    for numero in 0..26u8 {
        let tecla = Tecla::Letra(numero);
        if caracter_con_altgr(tecla.vk(), mayus, hkl) == Some(caracter) {
            return Some(tecla);
        }
    }
    for numero in 0..10u8 {
        let tecla = Tecla::Digito(numero);
        if caracter_con_altgr(tecla.vk(), mayus, hkl) == Some(caracter) {
            return Some(tecla);
        }
    }
    None
}

fn tecla_de_caracter(
    caracter: char,
    ctrl: bool,
    alt: bool,
    mayus: bool,
) -> Result<Tecla, String> {
    // Con Ctrl la letra puede llegar como carácter de control
    // (Ctrl+A = 0x01 … Ctrl+Z = 0x1A). Con Alt sola no: Alt+Tab llega como 0x09.
    if ctrl && ('\u{0001}'..='\u{001a}').contains(&caracter) {
        return Ok(Tecla::Letra(caracter as u8 - 1));
    }
    if ctrl && caracter == '\0' {
        return Ok(Tecla::Espacio);
    }
    if let Some(tecla) = tecla_especial(caracter) {
        return Ok(tecla);
    }
    if caracter.is_control() {
        return Err("Esa tecla no se puede usar en un atajo".to_string());
    }
    let hkl = unsafe { GetKeyboardLayout(0) };
    if ctrl && alt
        && let Some(tecla) = tecla_que_escribe_altgr(caracter, mayus, hkl)
    {
        return Ok(tecla);
    }
    if u32::from(caracter) > 0xFFFF {
        return Err("Esa tecla no se puede usar en un atajo".to_string());
    }
    let vk = unsafe { VkKeyScanExW(caracter as u16, hkl) };
    if vk == -1 {
        return Err("Esa tecla no se puede usar en un atajo".to_string());
    }
    Tecla::desde_vk((vk as u16 & 0xff) as u8)
        .ok_or_else(|| "Esa tecla no se puede usar en un atajo".to_string())
}

fn bloquear<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|envenenado| envenenado.into_inner())
}

fn hilo_actual() -> u32 {
    unsafe { GetCurrentThreadId() }
}

fn mods_de(combinacion: &Combinacion) -> HOT_KEY_MODIFIERS {
    let mut bits = MOD_NOREPEAT.0;
    if combinacion.ctrl {
        bits |= MOD_CONTROL.0;
    }
    if combinacion.alt {
        bits |= MOD_ALT.0;
    }
    if combinacion.mayus {
        bits |= MOD_SHIFT.0;
    }
    if combinacion.win {
        bits |= MOD_WIN.0;
    }
    HOT_KEY_MODIFIERS(bits)
}

fn registrar_hotkey(id: i32, combinacion: &Combinacion) -> bool {
    unsafe { RegisterHotKey(None, id, mods_de(combinacion), combinacion.tecla.vk()).is_ok() }
}

fn quitar_hotkey(id: i32) {
    unsafe {
        let _ = UnregisterHotKey(None, id);
    }
}

type Errores = Vec<Option<String>>;

#[derive(Default)]
struct Estado {
    registradas: Vec<(i32, Combinacion)>,
    guardadas: Vec<Option<Combinacion>>,
    suspendido: bool,
}

impl Estado {
    fn limpiar(&mut self) {
        for (id, _) in self.registradas.drain(..) {
            quitar_hotkey(id);
        }
    }

    fn poner(&mut self, lista: &[Option<Combinacion>]) -> Errores {
        self.limpiar();
        let mut errores = vec![None; lista.len()];
        let mut guardadas = vec![None; lista.len()];
        let mut vistas: HashSet<Combinacion> = HashSet::new();
        for (posicion, elemento) in lista.iter().enumerate() {
            let Some(combinacion) = elemento else {
                continue;
            };
            if !vistas.insert(*combinacion) {
                errores[posicion] =
                    Some(format!("Repetido: ya lo usa otro atajo ({combinacion})"));
                continue;
            }
            let id = match i32::try_from(posicion + 1) {
                Ok(id) if id <= 0xBFFF => id,
                _ => {
                    errores[posicion] = Some("Demasiados atajos".to_string());
                    continue;
                }
            };
            if registrar_hotkey(id, combinacion) {
                if self.suspendido {
                    // Mientras se captura se comprueba el conflicto sin dejar
                    // el atajo activo.
                    quitar_hotkey(id);
                } else {
                    self.registradas.push((id, *combinacion));
                }
                guardadas[posicion] = Some(*combinacion);
            } else {
                errores[posicion] = Some(format!("Otra aplicación ya usa {combinacion}"));
            }
        }
        self.guardadas = guardadas;
        errores
    }

    fn suspender(&mut self) {
        if self.suspendido {
            return;
        }
        self.limpiar();
        self.suspendido = true;
    }

    fn reanudar(&mut self) -> Errores {
        let mut errores = vec![None; self.guardadas.len()];
        if !self.suspendido {
            return errores;
        }
        self.suspendido = false;
        self.limpiar();
        for (posicion, guardada) in self.guardadas.iter_mut().enumerate() {
            let Some(combinacion) = *guardada else {
                continue;
            };
            let id = match i32::try_from(posicion + 1) {
                Ok(id) if id <= 0xBFFF => id,
                _ => {
                    errores[posicion] = Some("Demasiados atajos".to_string());
                    *guardada = None;
                    continue;
                }
            };
            if registrar_hotkey(id, &combinacion) {
                self.registradas.push((id, combinacion));
            } else {
                errores[posicion] = Some(format!("Otra aplicación ya usa {combinacion}"));
                *guardada = None;
            }
        }
        errores
    }
}

enum Trabajo {
    Poner(Vec<Option<Combinacion>>, Sender<Errores>),
    Suspender(Sender<()>),
    Reanudar(Sender<Errores>),
}

struct Hilo {
    id: u32,
    unir: Option<JoinHandle<()>>,
    fin: Mutex<mpsc::Receiver<()>>,
}

/// Desregistra los atajos al salir del hilo, incluso si un callback entra en pánico.
struct Limpieza(Arc<Mutex<Estado>>);

impl Drop for Limpieza {
    fn drop(&mut self) {
        bloquear(&self.0).limpiar();
    }
}

/// Atajos globales registrados en un hilo propio con cola de mensajes.
pub struct Atajos {
    estado: Arc<Mutex<Estado>>,
    cola: Arc<Mutex<VecDeque<Trabajo>>>,
    hilo: Option<Hilo>,
}

impl Atajos {
    /// Arranca el hilo de atajos; `al_pulsar` recibe la posición del atajo
    /// pulsado en la última lista pasada a `poner`.
    pub fn nuevo(al_pulsar: impl Fn(usize) + Send + 'static) -> Self {
        let estado = Arc::new(Mutex::new(Estado::default()));
        let cola = Arc::new(Mutex::new(VecDeque::new()));
        let (tx_id, rx_id) = mpsc::channel();
        let (tx_fin, rx_fin) = mpsc::channel();
        let estado_hilo = Arc::clone(&estado);
        let cola_hilo = Arc::clone(&cola);
        let creado = thread::Builder::new()
            .name("atajos".to_string())
            .spawn(move || hilo_atajos(estado_hilo, cola_hilo, tx_id, tx_fin, al_pulsar));
        match creado {
            Ok(unir) => match rx_id.recv() {
                Ok(id) => Atajos {
                    estado,
                    cola,
                    hilo: Some(Hilo {
                        id,
                        unir: Some(unir),
                        fin: Mutex::new(rx_fin),
                    }),
                },
                Err(_) => {
                    let _ = unir.join();
                    Atajos {
                        estado,
                        cola,
                        hilo: None,
                    }
                }
            },
            Err(_) => Atajos {
                estado,
                cola,
                hilo: None,
            },
        }
    }

    /// Sustituye todos los atajos y devuelve el error de cada posición, si lo hay.
    pub fn poner(&self, lista: &[Option<Combinacion>]) -> Vec<Option<String>> {
        let no_disponible = || vec![Some("Los atajos no están disponibles".to_string()); lista.len()];
        let Some(hilo) = &self.hilo else {
            return no_disponible();
        };
        if hilo_actual() == hilo.id {
            return bloquear(&self.estado).poner(lista);
        }
        let (tx, rx) = mpsc::channel();
        let mut cola = bloquear(&self.cola);
        cola.push_back(Trabajo::Poner(lista.to_vec(), tx));
        if unsafe { PostThreadMessageW(hilo.id, WM_TRABAJO, WPARAM(0), LPARAM(0)) }.is_err() {
            cola.pop_back();
            return no_disponible();
        }
        drop(cola);
        rx.recv().unwrap_or_else(|_| no_disponible())
    }

    /// Desactiva todos los atajos mientras se captura una combinación nueva.
    pub fn suspender(&self) {
        let Some(hilo) = &self.hilo else {
            return;
        };
        if hilo_actual() == hilo.id {
            bloquear(&self.estado).suspender();
            return;
        }
        let (tx, rx) = mpsc::channel();
        let mut cola = bloquear(&self.cola);
        cola.push_back(Trabajo::Suspender(tx));
        if unsafe { PostThreadMessageW(hilo.id, WM_TRABAJO, WPARAM(0), LPARAM(0)) }.is_err() {
            cola.pop_back();
            return;
        }
        drop(cola);
        let _ = rx.recv();
    }

    /// Vuelve a activar los atajos guardados tras `suspender`.
    pub fn reanudar(&self) -> Vec<Option<String>> {
        let Some(hilo) = &self.hilo else {
            return Vec::new();
        };
        if hilo_actual() == hilo.id {
            return bloquear(&self.estado).reanudar();
        }
        let (tx, rx) = mpsc::channel();
        let mut cola = bloquear(&self.cola);
        cola.push_back(Trabajo::Reanudar(tx));
        if unsafe { PostThreadMessageW(hilo.id, WM_TRABAJO, WPARAM(0), LPARAM(0)) }.is_err() {
            cola.pop_back();
            return Vec::new();
        }
        drop(cola);
        rx.recv().unwrap_or_default()
    }
}

impl Drop for Atajos {
    fn drop(&mut self) {
        let Some(mut hilo) = self.hilo.take() else {
            return;
        };
        // WM_QUIT despierta GetMessage; el hilo desregistra los atajos y sale.
        let _ = unsafe { PostThreadMessageW(hilo.id, WM_QUIT, WPARAM(0), LPARAM(0)) };
        if hilo_actual() == hilo.id {
            // Llamado desde el propio callback: unirse a sí mismo bloquearía.
            return;
        }
        // Si el hilo está atascado en un callback, no bloquear más de medio segundo.
        let listo = match hilo.fin.get_mut() {
            Ok(receptor) => match receptor.recv_timeout(Duration::from_millis(500)) {
                Ok(()) | Err(RecvTimeoutError::Disconnected) => true,
                Err(RecvTimeoutError::Timeout) => false,
            },
            Err(_) => false,
        };
        if listo && let Some(unir) = hilo.unir.take() {
            let _ = unir.join();
        }
    }
}

fn atender_trabajos(estado: &Arc<Mutex<Estado>>, cola: &Arc<Mutex<VecDeque<Trabajo>>>) {
    loop {
        let trabajo = bloquear(cola).pop_front();
        let Some(trabajo) = trabajo else {
            break;
        };
        match trabajo {
            Trabajo::Poner(lista, respuesta) => {
                let errores = bloquear(estado).poner(&lista);
                let _ = respuesta.send(errores);
            }
            Trabajo::Suspender(respuesta) => {
                bloquear(estado).suspender();
                let _ = respuesta.send(());
            }
            Trabajo::Reanudar(respuesta) => {
                let errores = bloquear(estado).reanudar();
                let _ = respuesta.send(errores);
            }
        }
    }
}

fn hilo_atajos(
    estado: Arc<Mutex<Estado>>,
    cola: Arc<Mutex<VecDeque<Trabajo>>>,
    tx_id: Sender<u32>,
    tx_fin: Sender<()>,
    al_pulsar: impl Fn(usize) + Send + 'static,
) {
    let _limpieza = Limpieza(Arc::clone(&estado));
    // La cola de mensajes del hilo tiene que existir antes de anunciar su id.
    let mut mensaje = MSG::default();
    unsafe {
        let _ = PeekMessageW(&mut mensaje, None, 0, 0, PM_NOREMOVE);
    }
    let id_hilo = hilo_actual();
    if tx_id.send(id_hilo).is_err() {
        return;
    }
    loop {
        // GetMessageW: > 0 mensaje, 0 WM_QUIT, -1 error.
        let resultado = unsafe { GetMessageW(&mut mensaje, None, 0, 0) };
        if resultado.0 <= 0 {
            break;
        }
        if mensaje.message == WM_HOTKEY {
            let id = mensaje.wParam.0 as i32;
            if id >= 1 {
                let indice = (id - 1) as usize;
                let activo = bloquear(&estado)
                    .registradas
                    .iter()
                    .any(|(registrado, _)| *registrado == id);
                if activo {
                    al_pulsar(indice);
                }
            }
        } else if mensaje.message == WM_TRABAJO {
            atender_trabajos(&estado, &cola);
        }
    }
    bloquear(&estado).limpiar();
    let _ = tx_fin.send(());
}

#[cfg(test)]
mod pruebas {
    use super::*;
    use std::mem::size_of;
    use std::sync::MutexGuard;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP,
        SendInput, VIRTUAL_KEY, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN,
    };

    static CERROJO: Mutex<()> = Mutex::new(());

    fn turno() -> MutexGuard<'static, ()> {
        CERROJO
            .lock()
            .unwrap_or_else(|envenenado| envenenado.into_inner())
    }

    fn combinar(texto: &str) -> Combinacion {
        Combinacion::analizar(texto).expect("combinación válida en la prueba")
    }

    fn evento(vk: VIRTUAL_KEY, soltar: bool) -> INPUT {
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: 0,
                    dwFlags: if soltar {
                        KEYEVENTF_KEYUP
                    } else {
                        KEYBD_EVENT_FLAGS(0)
                    },
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }

    /// Pulsa y suelta la combinación con SendInput (solo para F13-F24 en pruebas).
    fn enviar(combinacion: &Combinacion) {
        let mut modificadores: Vec<VIRTUAL_KEY> = Vec::new();
        if combinacion.ctrl {
            modificadores.push(VK_LCONTROL);
        }
        if combinacion.alt {
            modificadores.push(VK_LMENU);
        }
        if combinacion.mayus {
            modificadores.push(VK_LSHIFT);
        }
        if combinacion.win {
            modificadores.push(VK_LWIN);
        }
        let tecla = VIRTUAL_KEY(combinacion.tecla.vk() as u16);
        let mut entradas = Vec::new();
        for vk in &modificadores {
            entradas.push(evento(*vk, false));
        }
        entradas.push(evento(tecla, false));
        entradas.push(evento(tecla, true));
        for vk in modificadores.iter().rev() {
            entradas.push(evento(*vk, true));
        }
        let enviadas = unsafe { SendInput(&entradas, size_of::<INPUT>() as i32) };
        assert_eq!(
            enviadas as usize,
            entradas.len(),
            "SendInput no pudo enviar las teclas"
        );
    }

    #[test]
    fn analisis_y_texto_canonico() {
        let casos = [
            ("Ctrl+Alt+R", "Ctrl+Alt+R"),
            ("ctrl+alt+r", "Ctrl+Alt+R"),
            ("Control+Alt+R", "Ctrl+Alt+R"),
            ("  Ctrl + Alt + R  ", "Ctrl+Alt+R"),
            ("Shift+F9", "Mayús+F9"),
            ("Mayús+F9", "Mayús+F9"),
            ("Win+F9", "Win+F9"),
            ("Alt+Shift+Ctrl+Num+", "Ctrl+Alt+Mayús+Num+"),
            ("Ctrl+Alt+RePág", "Ctrl+Alt+RePág"),
            ("Ctrl+Alt+AvPag", "Ctrl+Alt+AvPág"),
            ("Ctrl+Alt+Insert", "Ctrl+Alt+Insert"),
            ("Ctrl+Supr", "Ctrl+Supr"),
            ("Ctrl+Espacio", "Ctrl+Espacio"),
            ("Ctrl+Alt+Arriba", "Ctrl+Alt+Arriba"),
            ("Ctrl+Alt+Abajo", "Ctrl+Alt+Abajo"),
            ("Ctrl+Alt+Izquierda", "Ctrl+Alt+Izquierda"),
            ("Ctrl+Alt+Derecha", "Ctrl+Alt+Derecha"),
            ("Ctrl+Alt+Mayús+F13", "Ctrl+Alt+Mayús+F13"),
            ("F9", "F9"),
            ("Pausa", "Pausa"),
            ("ImprPant", "ImprPant"),
            ("Mayús+Pausa", "Mayús+Pausa"),
            ("Ctrl+Num0", "Ctrl+Num0"),
            ("Ctrl+Alt+Num+", "Ctrl+Alt+Num+"),
            ("Alt+Num-", "Alt+Num-"),
            ("Ctrl+Num*", "Ctrl+Num*"),
            ("Ctrl+Num/", "Ctrl+Num/"),
            ("Ctrl+Num.", "Ctrl+Num."),
            ("Ctrl+F24", "Ctrl+F24"),
            ("Ctrl+Alt+E", "Ctrl+Alt+E"),
        ];
        for (entrada, esperado) in casos {
            let combinacion = Combinacion::analizar(entrada)
                .unwrap_or_else(|error| panic!("«{entrada}» debería valer: {error}"));
            assert_eq!(combinacion.texto(), esperado, "entrada: {entrada}");
        }
    }

    #[test]
    fn ida_y_vuelta() {
        let textos = [
            "Ctrl+Alt+R",
            "Mayús+F9",
            "Win+F9",
            "Ctrl+Alt+Mayús+F13",
            "Ctrl+RePág",
            "Ctrl+Alt+Num+",
            "Ctrl+Num.",
            "Alt+Num-",
            "Ctrl+Alt+Arriba",
            "Ctrl+Alt+Abajo",
            "Ctrl+Alt+Izquierda",
            "Ctrl+Alt+Derecha",
            "Ctrl+Alt+Inicio",
            "Ctrl+Alt+Fin",
            "Ctrl+Supr",
            "Ctrl+Alt+Insert",
            "Ctrl+Alt+AvPág",
            "Ctrl+Espacio",
            "Mayús+Pausa",
            "F24",
            "Pausa",
            "ImprPant",
            "Ctrl+Alt+Mayús+F24",
        ];
        for texto in textos {
            let combinacion = combinar(texto);
            assert_eq!(combinacion.texto(), texto);
            assert_eq!(combinar(&combinacion.texto()), combinacion);
            assert_eq!(combinacion.to_string(), texto);
            assert_eq!(texto.parse::<Combinacion>().expect("FromStr"), combinacion);
        }
    }

    #[test]
    fn exige_modificador_salvo_funciones_pausa_e_imprpant() {
        for texto in [
            "R",
            "r",
            "1",
            "Arriba",
            "Espacio",
            "Num5",
            "Inicio",
            "Supr",
            "Mayús+R",
            "Mayús+r",
            "Mayús+1",
            "Mayús+Izquierda",
            "Mayús+Espacio",
        ] {
            assert!(
                Combinacion::analizar(texto).is_err(),
                "«{texto}» no debería valer sin Ctrl, Alt o Win"
            );
        }
        let error = Combinacion::analizar("Mayús+R").expect_err("Mayús+R sola no vale");
        assert!(
            error.contains("Mayús") && error.contains("letra"),
            "mensaje inesperado: {error}"
        );
        for numero in 1..=24 {
            let texto = format!("F{numero}");
            assert!(
                Combinacion::analizar(&texto).is_ok(),
                "«{texto}» debería valer sola"
            );
        }
        assert!(Combinacion::analizar("Pausa").is_ok());
        assert!(Combinacion::analizar("ImprPant").is_ok());
        for texto in [
            "Ctrl+R",
            "Alt+R",
            "Win+F9",
            "Ctrl+1",
            "Alt+Arriba",
            "Win+Num5",
            "Ctrl+Espacio",
        ] {
            assert!(
                Combinacion::analizar(texto).is_ok(),
                "«{texto}» debería valer"
            );
        }
    }

    #[test]
    fn rechaza_reservadas() {
        for texto in [
            "Alt+F4",
            "Alt+Tab",
            "Alt+Mayús+Tab",
            "Ctrl+Alt+Tab",
            "Alt+Esc",
            "Ctrl+Esc",
            "Ctrl+Mayús+Esc",
            "Alt+Espacio",
            "Ctrl+Alt+Supr",
            "Ctrl+Alt+Delete",
            "Win+L",
            "Win+D",
            "Win+E",
            "Win+R",
            "Win+Tab",
            "Win+Espacio",
        ] {
            let error = Combinacion::analizar(texto).expect_err(texto);
            assert!(
                error.contains("reservada"),
                "«{texto}» debería estar reservada: {error}"
            );
        }
        for texto in [
            "Ctrl+Alt+F4",
            "Ctrl+Alt+L",
            "Ctrl+Alt+R",
            "Win+F9",
            "Ctrl+Shift+F4",
        ] {
            assert!(
                Combinacion::analizar(texto).is_ok(),
                "«{texto}» no está reservada"
            );
        }
    }

    #[test]
    fn rechaza_textos_invalidos() {
        for texto in [
            "",
            "   ",
            "Ctrl+",
            "Ctrl+Foo",
            "F25",
            "F0",
            "Ctrl+Alt+Ñ",
            "Ctrl+Tab",
            "Tab",
            "Esc",
            "Intro",
            "Retroceso",
            "Ctrl+Alt+Shift",
        ] {
            assert!(
                Combinacion::analizar(texto).is_err(),
                "«{texto}» debería rechazarse"
            );
        }
    }

    #[test]
    fn aviso_de_altgr_y_tecla_fisica() {
        assert!(combinar("Ctrl+F5").aviso().is_none());
        assert!(combinar("Ctrl+Alt+Mayús+F13").aviso().is_none());
        assert!(combinar("Ctrl+Alt+Win+F9").aviso().is_none());

        let hkl = unsafe { GetKeyboardLayout(0) };
        if let Some(caracter) = caracter_con_altgr(0x45, false, hkl) {
            // En español Ctrl+Alt+E escribe € con AltGr.
            let combinacion = combinar("Ctrl+Alt+E");
            let aviso = combinacion
                .aviso()
                .expect("Ctrl+Alt+E escribe un carácter con AltGr");
            assert!(aviso.contains("Ctrl+Alt+E"), "{aviso}");
            assert!(aviso.contains("AltGr"), "{aviso}");
            assert!(aviso.contains(&caracter.to_string()), "{aviso}");
            assert_eq!(
                Combinacion::de_tecla(&caracter.to_string(), true, true, false, false)
                    .expect("carácter transformado por AltGr"),
                combinacion
            );
        }
        if let Some(caracter) = caracter_con_altgr(0x31, false, hkl) {
            // En español Ctrl+Alt+1 escribe | con AltGr.
            assert_eq!(
                Combinacion::de_tecla(&caracter.to_string(), true, true, false, false)
                    .expect("carácter transformado por AltGr"),
                combinar("Ctrl+Alt+1")
            );
        }
    }

    #[test]
    fn de_tecla_resuelve_especiales_control_y_letras() {
        let casos = [
            ("\u{F70C}", false, false, false, false, "F9"),
            ("\u{F70C}", true, false, false, false, "Ctrl+F9"),
            ("\u{F70C}", true, false, true, false, "Ctrl+Mayús+F9"),
            ("\u{F700}", true, false, false, false, "Ctrl+Arriba"),
            ("\u{F701}", true, false, false, false, "Ctrl+Abajo"),
            ("\u{F702}", true, false, false, false, "Ctrl+Izquierda"),
            ("\u{F703}", true, false, false, false, "Ctrl+Derecha"),
            ("\u{F727}", false, true, false, false, "Alt+Insert"),
            ("\u{F729}", true, false, false, false, "Ctrl+Inicio"),
            ("\u{F72B}", true, false, false, false, "Ctrl+Fin"),
            ("\u{F72C}", true, false, false, false, "Ctrl+RePág"),
            ("\u{F72D}", true, false, false, false, "Ctrl+AvPág"),
            ("\u{F730}", false, false, false, false, "Pausa"),
            ("\u{F731}", false, false, false, false, "ImprPant"),
            ("\u{007f}", true, false, false, false, "Ctrl+Supr"),
            ("\u{0012}", true, false, false, false, "Ctrl+R"),
            ("\u{0001}", true, false, false, false, "Ctrl+A"),
            ("\u{001a}", true, false, false, false, "Ctrl+Z"),
            ("\u{0009}", true, false, false, false, "Ctrl+I"),
            ("\u{0000}", true, false, false, false, "Ctrl+Espacio"),
            ("r", true, false, false, false, "Ctrl+R"),
            ("R", true, false, true, false, "Ctrl+Mayús+R"),
            ("r", false, true, false, false, "Alt+R"),
            ("5", true, true, false, false, "Ctrl+Alt+5"),
            ("\u{0020}", true, false, false, false, "Ctrl+Espacio"),
            ("\u{F713}", true, true, true, false, "Ctrl+Alt+Mayús+F16"),
        ];
        for (texto, ctrl, alt, mayus, win, esperado) in casos {
            let obtenida = Combinacion::de_tecla(texto, ctrl, alt, mayus, win)
                .unwrap_or_else(|error| panic!("de_tecla({texto:?}) falló: {error}"));
            assert_eq!(obtenida, combinar(esperado), "de_tecla({texto:?})");
        }

        for texto in ["", "ab", "ñ"] {
            assert!(
                Combinacion::de_tecla(texto, true, false, false, false).is_err(),
                "de_tecla({texto:?}) debería fallar"
            );
        }
        assert!(Combinacion::de_tecla("r", false, false, true, false).is_err());
        assert!(
            Combinacion::de_tecla("\u{7f}", true, true, false, false)
                .expect_err("Ctrl+Alt+Supr está reservada")
                .contains("reservada")
        );
        assert!(
            Combinacion::de_tecla("\u{F707}", false, true, false, false)
                .expect_err("Alt+F4 está reservada")
                .contains("reservada")
        );
        assert!(
            Combinacion::de_tecla("\u{001b}", true, false, true, false)
                .expect_err("Ctrl+Mayús+Esc está reservada")
                .contains("reservada")
        );
        assert!(
            Combinacion::de_tecla("\u{0009}", false, true, false, false)
                .expect_err("Alt+Tab está reservada")
                .contains("reservada")
        );
        assert!(Combinacion::de_tecla("\u{0009}", false, false, false, false).is_err());
    }

    #[test]
    fn duplicados_en_la_lista() {
        let _turno = turno();
        let atajos = Atajos::nuevo(|_| {});
        let combinacion = combinar("Ctrl+Alt+Mayús+F14");
        let errores = atajos.poner(&[Some(combinacion), None, Some(combinacion)]);
        assert_eq!(errores.len(), 3);
        assert!(errores[0].is_none(), "{errores:?}");
        assert!(errores[1].is_none(), "{errores:?}");
        let mensaje = errores[2].as_deref().unwrap_or("");
        assert!(mensaje.starts_with("Repetido: ya lo usa"), "{mensaje}");
        assert!(mensaje.contains("Ctrl+Alt+Mayús+F14"), "{mensaje}");

        // La primera sí quedó registrada: otro Atajos choca con ella.
        let otro = Atajos::nuevo(|_| {});
        let choque = otro.poner(&[Some(combinacion)]);
        assert!(
            choque[0]
                .as_deref()
                .unwrap_or("")
                .contains("Otra aplicación ya usa"),
            "{choque:?}"
        );
    }

    #[test]
    fn conflicto_entre_dos_atajos_y_limpieza_al_soltar() {
        let _turno = turno();
        let combinacion = combinar("Ctrl+Alt+Mayús+F13");
        let primero = Atajos::nuevo(|_| {});
        assert_eq!(primero.poner(&[Some(combinacion)]), vec![None]);
        // Sustituir por la misma en el mismo Atajos no es conflicto.
        assert_eq!(primero.poner(&[Some(combinacion)]), vec![None]);

        let segundo = Atajos::nuevo(|_| {});
        let errores = segundo.poner(&[Some(combinacion)]);
        assert_eq!(errores.len(), 1);
        let mensaje = errores[0].as_deref().unwrap_or("");
        assert!(mensaje.contains("Otra aplicación ya usa"), "{mensaje}");
        assert!(mensaje.contains("Ctrl+Alt+Mayús+F13"), "{mensaje}");

        // Al soltar el primero se desregistra y el segundo puede usarla.
        drop(primero);
        assert_eq!(segundo.poner(&[Some(combinacion)]), vec![None]);
        drop(segundo);
    }

    #[test]
    fn send_input_dispara_el_atajo() {
        let _turno = turno();
        let (tx, rx) = mpsc::channel();
        let atajos = Atajos::nuevo(move |indice| {
            let _ = tx.send(indice);
        });
        let combinacion = combinar("Ctrl+Alt+Mayús+F13");
        assert_eq!(atajos.poner(&[None, Some(combinacion)]), vec![None, None]);
        enviar(&combinacion);
        let indice = rx
            .recv_timeout(Duration::from_secs(3))
            .expect("no llegó el WM_HOTKEY");
        assert_eq!(indice, 1);
    }

    #[test]
    fn suspender_y_reanudar() {
        let _turno = turno();
        let (tx, rx) = mpsc::channel();
        let atajos = Atajos::nuevo(move |indice| {
            let _ = tx.send(indice);
        });
        let combinacion = combinar("Ctrl+Alt+Mayús+F15");
        assert_eq!(atajos.poner(&[Some(combinacion)]), vec![None]);
        atajos.suspender();
        enviar(&combinacion);
        assert!(
            rx.recv_timeout(Duration::from_millis(300)).is_err(),
            "sonó estando suspendido"
        );
        assert!(atajos.reanudar().iter().all(Option::is_none));
        enviar(&combinacion);
        let indice = rx
            .recv_timeout(Duration::from_secs(3))
            .expect("no sonó tras reanudar");
        assert_eq!(indice, 0);

        // Poner mientras está suspendido no lo deja activo hasta reanudar.
        atajos.suspender();
        let nuevo = combinar("Ctrl+Alt+Mayús+F16");
        let errores = atajos.poner(&[Some(nuevo)]);
        assert_eq!(errores, vec![None]);
        enviar(&nuevo);
        assert!(
            rx.recv_timeout(Duration::from_millis(300)).is_err(),
            "sonó mientras estaba suspendido"
        );
        assert!(atajos.reanudar().iter().all(Option::is_none));
        enviar(&nuevo);
        let indice = rx
            .recv_timeout(Duration::from_secs(3))
            .expect("no sonó el nuevo tras reanudar");
        assert_eq!(indice, 0);
    }

    #[test]
    fn suspender_libera_y_poner_suspendido_comprueba_conflictos() {
        let _turno = turno();
        let combinacion = combinar("Ctrl+Alt+Mayús+F18");
        let primero = Atajos::nuevo(|_| {});
        assert_eq!(primero.poner(&[Some(combinacion)]), vec![None]);
        primero.suspender();

        // Mientras está suspendido la combinación queda libre.
        let segundo = Atajos::nuevo(|_| {});
        assert_eq!(segundo.poner(&[Some(combinacion)]), vec![None]);
        // Ponerla en el primero estando suspendido detecta el conflicto sin activarla.
        let errores = primero.poner(&[Some(combinacion)]);
        assert!(
            errores[0]
                .as_deref()
                .unwrap_or("")
                .contains("Otra aplicación ya usa"),
            "{errores:?}"
        );
        drop(segundo);
        assert!(primero.reanudar().iter().all(Option::is_none));
        assert_eq!(primero.poner(&[Some(combinacion)]), vec![None]);
    }

    #[test]
    fn atajos_y_combinacion_son_send_y_sync() {
        fn comprobar<T: Send + Sync>() {}
        comprobar::<Atajos>();
        comprobar::<Combinacion>();
    }

    #[test]
    fn soltar_desde_el_propio_callback_no_bloquea() {
        let _turno = turno();
        let contenedor: Arc<Mutex<Option<Atajos>>> = Arc::new(Mutex::new(None));
        let (tx, rx) = mpsc::channel();
        let contenedor_callback = Arc::clone(&contenedor);
        let atajos = Atajos::nuevo(move |indice| {
            let quitado = bloquear(&contenedor_callback).take();
            drop(quitado);
            let _ = tx.send(indice);
        });
        *bloquear(&contenedor) = Some(atajos);
        let combinacion = combinar("Ctrl+Alt+Mayús+F17");
        {
            let guardado = bloquear(&contenedor);
            let atajos = guardado.as_ref().expect("Atajos colocado");
            assert_eq!(atajos.poner(&[Some(combinacion)]), vec![None]);
        }
        enviar(&combinacion);
        let indice = rx
            .recv_timeout(Duration::from_secs(3))
            .expect("no llegó el aviso del callback");
        assert_eq!(indice, 0);

        // El hilo suelta los registros al terminar; se reintenta un poco.
        let otro = Atajos::nuevo(|_| {});
        let mut errores = otro.poner(&[Some(combinacion)]);
        for _ in 0..100 {
            if errores == vec![None] {
                break;
            }
            thread::sleep(Duration::from_millis(10));
            errores = otro.poner(&[Some(combinacion)]);
        }
        assert_eq!(errores, vec![None]);
    }
}
