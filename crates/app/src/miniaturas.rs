//! Miniaturas estáticas para elegir pantalla o ventana.
//!
//! Coordenadas y tamaños en píxeles físicos: el proceso debe ser PerMonitorV2
//! (manifiesto o `SetProcessDpiAwarenessContext`). Este módulo no cambia la
//! conciencia DPI del proceso.
//!
//! Límite de `de_ventana`: `PrintWindow` envía mensajes síncronos a la ventana y no
//! tiene timeout. `IsHungAppWindow` descarta las que Windows ya da por colgadas, pero
//! una ventana puede bloquearse justo después de la comprobación (o tardar hasta 5 s
//! en marcarse como colgada). Por eso hay que llamar a `de_ventana` desde un hilo
//! prescindible, nunca desde el hilo de la interfaz.
//!
//! Features de `windows` 0.62.2 que usa este módulo: `Win32_Foundation`,
//! `Win32_Graphics_Gdi`, `Win32_Graphics_Dwm`, `Win32_Storage_Xps` (PrintWindow),
//! `Win32_UI_Shell`, `Win32_UI_WindowsAndMessaging` y `Win32_System_Com`.
//! Las pruebas usan además `Win32_UI_HiDpi`, `Win32_System_Threading` y
//! `Win32_System_LibraryLoader`.

use std::ffi::c_void;
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, RECT, SIZE};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDIBits, GetDC,
    GetMonitorInfoW, GetObjectW, ReleaseDC, SelectObject, BITMAP, BITMAPINFO, BITMAPINFOHEADER,
    BI_RGB, CAPTUREBLT, DIB_RGB_COLORS, HDC, HGDIOBJ, HMONITOR, MONITORINFO, ROP_CODE, SRCCOPY,
};
use windows::Win32::Storage::Xps::{PrintWindow, PRINT_WINDOW_FLAGS};
use windows::Win32::System::Com::{
    CoInitializeEx, CoUninitialize, IBindCtx, COINIT_APARTMENTTHREADED,
};
use windows::Win32::UI::Shell::{
    IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_THUMBNAILONLY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowRect, IsHungAppWindow, IsIconic, IsWindow, PW_RENDERFULLCONTENT,
};

/// Imagen RGBA de 8 bits por canal, siempre opaca (alfa 255).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Imagen {
    pub ancho: u32,
    pub alto: u32,
    pub rgba: Vec<u8>,
}

/// Miniatura de un monitor completo.
pub fn de_pantalla(hmonitor: isize, max: (u32, u32)) -> Option<Imagen> {
    let rect = rect_monitor(hmonitor)?;
    let ancho = u32::try_from(rect.right as i64 - rect.left as i64).ok().filter(|&a| a > 0)?;
    let alto = u32::try_from(rect.bottom as i64 - rect.top as i64).ok().filter(|&a| a > 0)?;
    capturar_rect(rect.left, rect.top, ancho, alto, max)
}

/// Miniatura de un área del monitor, en píxeles físicos relativos a su esquina
/// superior izquierda. Si el área se sale del monitor se recorta a sus límites.
pub fn de_area(
    hmonitor: isize,
    x: u32,
    y: u32,
    ancho: u32,
    alto: u32,
    max: (u32, u32),
) -> Option<Imagen> {
    if ancho == 0 || alto == 0 {
        return None;
    }
    let monitor = rect_monitor(hmonitor)?;
    let izq = monitor.left as i64 + i64::from(x);
    let arriba = monitor.top as i64 + i64::from(y);
    let der = (izq + i64::from(ancho)).min(monitor.right as i64);
    let abajo = (arriba + i64::from(alto)).min(monitor.bottom as i64);
    let izq = izq.max(monitor.left as i64);
    let arriba = arriba.max(monitor.top as i64);
    if der <= izq || abajo <= arriba {
        return None;
    }
    capturar_rect(
        izq as i32,
        arriba as i32,
        (der - izq) as u32,
        (abajo - arriba) as u32,
        max,
    )
}

/// Miniatura de una ventana visible con `PrintWindow(PW_RENDERFULLCONTENT)`,
/// recortando el marco invisible de DWM. Minimizada, colgada, vacía o negra: `None`.
pub fn de_ventana(hwnd: isize, max: (u32, u32)) -> Option<Imagen> {
    if hwnd == 0 {
        return None;
    }
    let ventana = HWND(hwnd as *mut c_void);
    unsafe {
        if !IsWindow(Some(ventana)).as_bool()
            || IsIconic(ventana).as_bool()
            || IsHungAppWindow(ventana).as_bool()
        {
            return None;
        }
    }

    let mut rect_ventana = RECT::default();
    unsafe { GetWindowRect(ventana, &mut rect_ventana).ok()? };
    let ancho = u32::try_from(rect_ventana.right as i64 - rect_ventana.left as i64)
        .ok()
        .filter(|&a| a > 0)?;
    let alto = u32::try_from(rect_ventana.bottom as i64 - rect_ventana.top as i64)
        .ok()
        .filter(|&a| a > 0)?;

    let mut dibujo = nuevo_dibujo(ancho, alto)?;
    let ok = unsafe {
        PrintWindow(
            ventana,
            dibujo.dc.0,
            PRINT_WINDOW_FLAGS(PW_RENDERFULLCONTENT),
        )
    };
    if !ok.as_bool() {
        return None;
    }

    // El bitmap incluye los bordes invisibles que DWM añade; se recortan.
    let mut borde = RECT::default();
    let hay_borde = unsafe {
        DwmGetWindowAttribute(
            ventana,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&mut borde as *mut RECT).cast::<c_void>(),
            size_of::<RECT>() as u32,
        )
        .is_ok()
    };
    let (rx, ry, rw, rh) = if hay_borde {
        recorte(&rect_ventana, &borde, ancho, alto)
    } else {
        (0, 0, ancho, alto)
    };
    let (dw, dh) = dimensiones_destino(rw, rh, max)?;

    let datos = dibujo.datos();
    let mut bgra = if (rx, ry, rw, rh) == (0, 0, ancho, alto) {
        datos.to_vec()
    } else {
        recortar(datos, ancho, rx, ry, rw, rh)
    };
    if es_negra(&bgra) {
        return None;
    }
    Some(ajustar_bgra(&mut bgra, rw, rh, (dw, dh)))
}

/// Miniatura real de un archivo (vídeo, imagen...) con `IShellItemImageFactory`.
/// Sin icono de reserva: si el shell no ofrece miniatura, `None`.
pub fn de_video(ruta: &Path, max: (u32, u32)) -> Option<Imagen> {
    if max.0 == 0 || max.1 == 0 {
        return None;
    }
    let ruta_ancha: Vec<u16> = ruta.as_os_str().encode_wide().chain(Some(0)).collect();
    // El shell puede necesitar COM; se inicializa aquí para que se pueda llamar
    // desde cualquier hilo prescindible. Se libera al final, después de la fábrica.
    let _com = ComIniciado::nuevo();
    let fabrica: IShellItemImageFactory = unsafe {
        SHCreateItemFromParsingName(PCWSTR(ruta_ancha.as_ptr()), None::<&IBindCtx>).ok()?
    };
    let tam = SIZE {
        cx: i32::try_from(max.0).ok()?,
        cy: i32::try_from(max.1).ok()?,
    };
    let bitmap = BitmapGdi(unsafe { fabrica.GetImage(tam, SIIGBF_THUMBNAILONLY).ok()? });
    if bitmap.0.is_invalid() {
        return None;
    }

    let mut info = BITMAP::default();
    let leido = unsafe {
        GetObjectW(
            HGDIOBJ(bitmap.0.0),
            size_of::<BITMAP>() as i32,
            Some((&mut info as *mut BITMAP).cast::<c_void>()),
        )
    };
    if leido == 0 || info.bmWidth <= 0 || info.bmHeight <= 0 {
        return None;
    }
    let ancho = info.bmWidth as u32;
    let alto = info.bmHeight as u32;
    let (dw, dh) = dimensiones_destino(ancho, alto, max)?;

    let mut bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: info.bmWidth,
            biHeight: -info.bmHeight,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut datos = vec![0u8; ancho as usize * alto as usize * 4];
    let pantalla = DcPantalla::nuevo()?;
    let lineas = unsafe {
        GetDIBits(
            pantalla.0,
            bitmap.0,
            0,
            alto,
            Some(datos.as_mut_ptr().cast::<c_void>()),
            &mut bmi,
            DIB_RGB_COLORS,
        )
    };
    if lineas == 0 {
        return None;
    }
    Some(ajustar_bgra(&mut datos, ancho, alto, (dw, dh)))
}

fn rect_monitor(hmonitor: isize) -> Option<RECT> {
    let monitor = HMONITOR(hmonitor as *mut c_void);
    if monitor.is_invalid() {
        return None;
    }
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let ok = unsafe { GetMonitorInfoW(monitor, &mut info) };
    if !ok.as_bool() {
        return None;
    }
    let rect = info.rcMonitor;
    if rect.right <= rect.left || rect.bottom <= rect.top {
        return None;
    }
    Some(rect)
}

fn capturar_rect(x: i32, y: i32, ancho: u32, alto: u32, max: (u32, u32)) -> Option<Imagen> {
    let (dw, dh) = dimensiones_destino(ancho, alto, max)?;
    let mut dibujo = nuevo_dibujo(ancho, alto)?;
    {
        let pantalla = DcPantalla::nuevo()?;
        unsafe {
            BitBlt(
                dibujo.dc.0,
                0,
                0,
                ancho as i32,
                alto as i32,
                Some(pantalla.0),
                x,
                y,
                ROP_CODE(SRCCOPY.0 | CAPTUREBLT.0),
            )
            .ok()?;
        }
    }
    let datos = dibujo.datos();
    Some(ajustar_bgra(datos, ancho, alto, (dw, dh)))
}

/// Recorte visible dentro del bitmap de la ventana (coordenadas relativas a ella).
fn recorte(ventana: &RECT, borde: &RECT, ancho: u32, alto: u32) -> (u32, u32, u32, u32) {
    let x0 = (borde.left as i64 - ventana.left as i64).clamp(0, i64::from(ancho));
    let y0 = (borde.top as i64 - ventana.top as i64).clamp(0, i64::from(alto));
    let x1 = (borde.right as i64 - ventana.left as i64).clamp(0, i64::from(ancho));
    let y1 = (borde.bottom as i64 - ventana.top as i64).clamp(0, i64::from(alto));
    if x1 <= x0 || y1 <= y0 {
        return (0, 0, ancho, alto);
    }
    (x0 as u32, y0 as u32, (x1 - x0) as u32, (y1 - y0) as u32)
}

fn recortar(origen: &[u8], ancho: u32, x: u32, y: u32, rw: u32, rh: u32) -> Vec<u8> {
    let paso_origen = ancho as usize * 4;
    let paso_destino = rw as usize * 4;
    let mut salida = vec![0u8; paso_destino * rh as usize];
    for fila in 0..rh as usize {
        let inicio = (y as usize + fila) * paso_origen + x as usize * 4;
        salida[fila * paso_destino..(fila + 1) * paso_destino]
            .copy_from_slice(&origen[inicio..inicio + paso_destino]);
    }
    salida
}

/// Convierte BGRA a RGBA en el sitio y fuerza alfa opaco.
fn convertir_rgba(datos: &mut [u8]) {
    for pixel in datos.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
        pixel[3] = 255;
    }
}

/// Comprueba si todos los canales de color (en BGRA) son cero.
fn es_negra(bgra: &[u8]) -> bool {
    bgra.as_chunks::<4>()
        .0
        .iter()
        .all(|p| p[0] == 0 && p[1] == 0 && p[2] == 0)
}

/// Tamaño de salida que cabe en `max` conservando la proporción, sin ampliar.
fn dimensiones_destino(ancho: u32, alto: u32, max: (u32, u32)) -> Option<(u32, u32)> {
    if ancho == 0 || alto == 0 || max.0 == 0 || max.1 == 0 {
        return None;
    }
    if ancho <= max.0 && alto <= max.1 {
        return Some((ancho, alto));
    }
    let (w, h, mw, mh) = (
        u64::from(ancho),
        u64::from(alto),
        u64::from(max.0),
        u64::from(max.1),
    );
    if w * mh <= h * mw {
        // Manda el alto.
        let nh = mh;
        let nw = ((w * nh + h / 2) / h).clamp(1, mw);
        Some((nw as u32, nh as u32))
    } else {
        // Manda el ancho.
        let nw = mw;
        let nh = ((h * nw + w / 2) / w).clamp(1, mh);
        Some((nw as u32, nh as u32))
    }
}

/// Convierte un búfer BGRA del tamaño pedido en la `Imagen` RGBA final, reduciendo
/// si hace falta. No amplía nunca: `destino` sale de `dimensiones_destino`.
fn ajustar_bgra(bgra: &mut [u8], ancho: u32, alto: u32, destino: (u32, u32)) -> Imagen {
    if destino == (ancho, alto) {
        convertir_rgba(bgra);
        return Imagen {
            ancho,
            alto,
            rgba: bgra.to_vec(),
        };
    }
    Imagen {
        ancho: destino.0,
        alto: destino.1,
        rgba: reducir_bgra(bgra, ancho, alto, destino.0, destino.1),
    }
}

/// Pesos de solape exacto entre píxeles de destino (que ocupan `origen` unidades)
/// y de origen (que ocupan `destino` unidades). Por cada píxel de destino la suma
/// de pesos es `origen`.
fn pesos_areas(origen: u32, destino: u32) -> Vec<Vec<(u32, u32)>> {
    let origen = u64::from(origen);
    let destino = u64::from(destino);
    let mut salida = Vec::with_capacity(destino as usize);
    for d in 0..destino {
        let inicio = d * origen;
        let fin = (d + 1) * origen;
        let primero = inicio / destino;
        let ultimo = (fin - 1) / destino;
        let mut pesos = Vec::new();
        for i in primero..=ultimo {
            let solape = fin.min((i + 1) * destino) - inicio.max(i * destino);
            if solape > 0 {
                pesos.push((i as u32, solape as u32));
            }
        }
        salida.push(pesos);
    }
    salida
}

/// Reducción por promedio de área (filtro de caja con solapes fraccionarios),
/// separable en horizontal y vertical para ir rápida. Entra BGRA (el alfa de GDI
/// no es fiable y se ignora) y sale RGBA opaco.
fn reducir_bgra(origen: &[u8], ancho: u32, alto: u32, dw: u32, dh: u32) -> Vec<u8> {
    let pesos_x = pesos_areas(ancho, dw);
    let pesos_y = pesos_areas(alto, dh);
    let ancho_us = ancho as usize;
    let alto_us = alto as usize;
    let dw_us = dw as usize;

    // Pasada horizontal: ancho x alto -> dw x alto, en RGB.
    let mut intermedio = vec![0u8; dw_us * alto_us * 3];
    let mitad_x = ancho / 2;
    for y in 0..alto_us {
        let fila = &origen[y * ancho_us * 4..(y + 1) * ancho_us * 4];
        let fila_salida = &mut intermedio[y * dw_us * 3..(y + 1) * dw_us * 3];
        for (dx, pesos) in pesos_x.iter().enumerate() {
            let mut r = 0u32;
            let mut g = 0u32;
            let mut b = 0u32;
            for &(sx, peso) in pesos {
                let base = sx as usize * 4;
                r += u32::from(fila[base + 2]) * peso;
                g += u32::from(fila[base + 1]) * peso;
                b += u32::from(fila[base]) * peso;
            }
            let dst = dx * 3;
            fila_salida[dst] = ((r + mitad_x) / ancho) as u8;
            fila_salida[dst + 1] = ((g + mitad_x) / ancho) as u8;
            fila_salida[dst + 2] = ((b + mitad_x) / ancho) as u8;
        }
    }

    // Pasada vertical: dw x alto -> dw x dh, en RGBA opaco.
    let paso = dw_us * 3;
    let mut salida = vec![0u8; dw_us * dh as usize * 4];
    let mitad_y = alto / 2;
    for (dy, pesos) in pesos_y.iter().enumerate() {
        let fila_salida = &mut salida[dy * dw_us * 4..(dy + 1) * dw_us * 4];
        for dx in 0..dw_us {
            let mut r = 0u32;
            let mut g = 0u32;
            let mut b = 0u32;
            for &(sy, peso) in pesos {
                let base = sy as usize * paso + dx * 3;
                r += u32::from(intermedio[base]) * peso;
                g += u32::from(intermedio[base + 1]) * peso;
                b += u32::from(intermedio[base + 2]) * peso;
            }
            let dst = dx * 4;
            fila_salida[dst] = ((r + mitad_y) / alto) as u8;
            fila_salida[dst + 1] = ((g + mitad_y) / alto) as u8;
            fila_salida[dst + 2] = ((b + mitad_y) / alto) as u8;
            fila_salida[dst + 3] = 255;
        }
    }
    salida
}

// --- Envoltorios GDI: todo se libera con Drop, también al salir por error. ---

struct DcPantalla(HDC);

impl DcPantalla {
    fn nuevo() -> Option<Self> {
        let hdc = unsafe { GetDC(None) };
        if hdc.is_invalid() { None } else { Some(Self(hdc)) }
    }
}

impl Drop for DcPantalla {
    fn drop(&mut self) {
        unsafe {
            ReleaseDC(None, self.0);
        }
    }
}

struct DcMemoria(HDC);

impl Drop for DcMemoria {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteDC(self.0);
        }
    }
}

struct BitmapGdi(windows::Win32::Graphics::Gdi::HBITMAP);

impl Drop for BitmapGdi {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteObject(HGDIOBJ(self.0.0));
        }
    }
}

/// Restaura el objeto que estaba seleccionado en el DC antes de soltar el bitmap.
struct Seleccion {
    dc: HDC,
    anterior: HGDIOBJ,
}

impl Drop for Seleccion {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.anterior);
        }
    }
}

/// DIB de 32 bpp top-down (BGRA) con su DC de memoria y el bitmap seleccionado.
/// El orden de los campos importa: primero se deselecciona el bitmap, después se
/// borra el bitmap y por último el DC.
struct Dibujo {
    _seleccion: Seleccion,
    _bitmap: BitmapGdi,
    dc: DcMemoria,
    bits: *mut u8,
    ancho: usize,
    alto: usize,
}

impl Dibujo {
    fn datos(&mut self) -> &mut [u8] {
        unsafe { std::slice::from_raw_parts_mut(self.bits, self.ancho * self.alto * 4) }
    }
}

fn nuevo_dibujo(ancho: u32, alto: u32) -> Option<Dibujo> {
    let ancho_i = i32::try_from(ancho).ok().filter(|&a| a > 0)?;
    let alto_i = i32::try_from(alto).ok().filter(|&a| a > 0)?;
    unsafe {
        let pantalla = DcPantalla::nuevo()?;
        let dc = DcMemoria(CreateCompatibleDC(Some(pantalla.0)));
        if dc.0.is_invalid() {
            return None;
        }
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: ancho_i,
                biHeight: -alto_i, // negativo: top-down, la primera fila es la de arriba
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut c_void = std::ptr::null_mut();
        let bitmap = BitmapGdi(
            CreateDIBSection(Some(pantalla.0), &bmi, DIB_RGB_COLORS, &mut bits, None, 0).ok()?,
        );
        if bitmap.0.is_invalid() || bits.is_null() {
            return None;
        }
        let anterior = SelectObject(dc.0, HGDIOBJ(bitmap.0.0));
        if anterior.is_invalid() {
            return None;
        }
        Some(Dibujo {
            _seleccion: Seleccion {
                dc: dc.0,
                anterior,
            },
            _bitmap: bitmap,
            dc,
            bits: bits.cast::<u8>(),
            ancho: ancho as usize,
            alto: alto as usize,
        })
    }
}

struct ComIniciado(bool);

impl ComIniciado {
    fn nuevo() -> Self {
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        // S_OK o S_FALSE: lo inicializamos nosotros y hay que equilibrarlo.
        // RPC_E_CHANGED_MODE u otro error: ya estaba inicializado de otra forma.
        Self(hr.is_ok())
    }
}

impl Drop for ComIniciado {
    fn drop(&mut self) {
        if self.0 {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

#[cfg(test)]
mod pruebas {
    use super::*;
    use std::path::PathBuf;
    use std::sync::{Mutex, MutexGuard, Once};
    use std::time::{Duration, Instant};
    use windows::core::{w, BOOL};
    use windows::Win32::Foundation::{HINSTANCE, LPARAM, LRESULT, POINT, WPARAM};
    use windows::Win32::Graphics::Gdi::{MonitorFromPoint, MONITOR_DEFAULTTOPRIMARY};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Threading::{GetCurrentProcess, GetGuiResources, GR_GDIOBJECTS};
    use windows::Win32::UI::HiDpi::{
        AreDpiAwarenessContextsEqual, GetThreadDpiAwarenessContext, SetProcessDpiAwarenessContext,
        DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, PeekMessageW, RegisterClassExW,
        SetWindowPos, ShowWindow, TranslateMessage, HWND_TOPMOST, MSG, PM_REMOVE, SWP_NOMOVE,
        SWP_NOSIZE, SWP_SHOWWINDOW, SW_MINIMIZE, SW_SHOWNOACTIVATE, WINDOW_EX_STYLE, WNDCLASSEXW,
        WS_OVERLAPPEDWINDOW, WS_POPUP, WS_VISIBLE,
    };

    static CERROJO: Mutex<()> = Mutex::new(());
    static DPI: Once = Once::new();

    /// Serializa las pruebas que tocan el escritorio y fija PerMonitorV2 una vez.
    fn preparar() -> MutexGuard<'static, ()> {
        let guarda = CERROJO.lock().unwrap_or_else(|e| e.into_inner());
        DPI.call_once(|| {
            unsafe {
                let actual = GetThreadDpiAwarenessContext();
                if !AreDpiAwarenessContextsEqual(actual, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)
                    .as_bool()
                {
                    let _ = SetProcessDpiAwarenessContext(
                        DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
                    );
                }
            }
            let actual = unsafe { GetThreadDpiAwarenessContext() };
            assert!(
                unsafe {
                    AreDpiAwarenessContextsEqual(actual, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)
                }
                .as_bool(),
                "el proceso debe ser PerMonitorV2 para capturar en píxeles físicos"
            );
        });
        guarda
    }

    fn monitor_primario() -> isize {
        let monitor = unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) };
        monitor.0 as isize
    }

    struct VentanaPrueba(HWND);

    impl Drop for VentanaPrueba {
        fn drop(&mut self) {
            unsafe {
                let _ = DestroyWindow(self.0);
            }
        }
    }

    unsafe extern "system" fn proc_ventana(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    fn registrar_clase(nombre: PCWSTR) {
        unsafe {
            let instancia = GetModuleHandleW(None)
                .map(|m| HINSTANCE(m.0))
                .unwrap_or_default();
            let clase = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(proc_ventana),
                lpszClassName: nombre,
                hInstance: instancia,
                hbrBackground: windows::Win32::Graphics::Gdi::HBRUSH::default(),
                ..Default::default()
            };
            let _ = RegisterClassExW(&clase);
        }
    }

    fn crear_ventana(clase: PCWSTR, titulo: PCWSTR, estilo: windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE) -> VentanaPrueba {
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                clase,
                titulo,
                estilo,
                80,
                80,
                420,
                280,
                None,
                None,
                None,
                None,
            )
            .expect("crear ventana de prueba")
        };
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
        VentanaPrueba(hwnd)
    }

    fn soltar_mensajes() {
        let mut msg = MSG::default();
        unsafe {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }

    fn bombear(ms: u64) {
        let limite = Instant::now() + Duration::from_millis(ms);
        while Instant::now() < limite {
            soltar_mensajes();
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn png_miniatura(ruta: &Path, img: &Imagen) {
        let archivo = std::fs::File::create(ruta).expect("crear png");
        let mut codificador = png::Encoder::new(
            std::io::BufWriter::new(archivo),
            img.ancho,
            img.alto,
        );
        codificador.set_color(png::ColorType::Rgba);
        codificador.set_depth(png::BitDepth::Eight);
        let mut escritor = codificador.write_header().expect("cabecera png");
        escritor.write_image_data(&img.rgba).expect("datos png");
    }

    fn rgba_de(ancho: u32, alto: u32, f: impl Fn(u32, u32) -> [u8; 4]) -> Vec<u8> {
        let mut datos = Vec::with_capacity(ancho as usize * alto as usize * 4);
        for y in 0..alto {
            for x in 0..ancho {
                datos.extend_from_slice(&f(x, y));
            }
        }
        datos
    }

    #[test]
    fn dimensiones_destino_respeta_max_proporcion_y_no_amplia() {
        assert_eq!(dimensiones_destino(1920, 1080, (480, 480)), Some((480, 270)));
        assert_eq!(dimensiones_destino(1080, 1920, (480, 480)), Some((270, 480)));
        assert_eq!(dimensiones_destino(800, 600, (1000, 1000)), Some((800, 600)));
        assert_eq!(dimensiones_destino(1920, 1080, (1920, 1080)), Some((1920, 1080)));
        assert_eq!(dimensiones_destino(100, 50, (10, 10)), Some((10, 5)));
        assert_eq!(dimensiones_destino(1, 100, (10, 10)), Some((1, 10)));
        assert_eq!(dimensiones_destino(3000, 1000, (100, 100)), Some((100, 33)));
        assert_eq!(dimensiones_destino(0, 100, (10, 10)), None);
        assert_eq!(dimensiones_destino(100, 100, (0, 10)), None);
    }

    #[test]
    fn convertir_bgra_a_rgba_opaco() {
        let mut datos = vec![1, 2, 3, 0, 200, 150, 100, 10];
        convertir_rgba(&mut datos);
        assert_eq!(datos, vec![3, 2, 1, 255, 100, 150, 200, 255]);
    }

    /// Construye un búfer BGRA a partir de píxeles RGBA opacos.
    fn bgra_de(ancho: u32, alto: u32, f: impl Fn(u32, u32) -> [u8; 4]) -> Vec<u8> {
        rgba_de(ancho, alto, f)
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|p| [p[2], p[1], p[0], 255])
            .collect()
    }

    #[test]
    fn reducir_promedia_bloques_exactos() {
        // Cada bloque 2x2 es de un color; al reducir a 2x2 debe salir exactamente ese color.
        let colores = [
            [10u8, 20, 30, 255],
            [40, 50, 60, 255],
            [70, 80, 90, 255],
            [100, 110, 120, 255],
        ];
        let datos = bgra_de(4, 4, |x, y| colores[(y / 2 * 2 + x / 2) as usize]);
        let mini = reducir_bgra(&datos, 4, 4, 2, 2);
        let esperado: Vec<u8> = colores.iter().flat_map(|c| c.iter().copied()).collect();
        assert_eq!(mini, esperado);
    }

    #[test]
    fn reducir_promedio_por_area_con_fracciones() {
        // 3x1 -> 2x1: el destino 0 cubre 2/3 del píxel 0 y 1/3 del 1.
        let datos = bgra_de(3, 1, |x, _| match x {
            0 => [0, 0, 0, 255],
            1 => [100, 0, 0, 255],
            _ => [200, 0, 0, 255],
        });
        let mini = reducir_bgra(&datos, 3, 1, 2, 1);
        assert_eq!(mini[0], 33, "(0*2 + 100*1 + 1) / 3");
        assert_eq!(mini[4], 167, "(100*1 + 200*2 + 1) / 3");
        assert_eq!(mini[3], 255);
        assert_eq!(mini[7], 255);

        // 1x3 -> 1x2 en vertical.
        let datos = bgra_de(1, 3, |_, y| match y {
            0 => [0, 0, 0, 255],
            1 => [100, 0, 0, 255],
            _ => [200, 0, 0, 255],
        });
        let mini = reducir_bgra(&datos, 1, 3, 1, 2);
        assert_eq!(mini[0], 33);
        assert_eq!(mini[4], 167);
    }

    #[test]
    fn reducir_borde_recto_sin_sangrado() {
        // 8x8: mitad izquierda negra, mitad derecha blanca -> 4x4 con borde limpio.
        let datos = bgra_de(8, 8, |x, _| {
            if x < 4 { [0, 0, 0, 255] } else { [255, 255, 255, 255] }
        });
        let mini = reducir_bgra(&datos, 8, 8, 4, 4);
        for y in 0..4 {
            for x in 0..4 {
                let i = ((y * 4 + x) * 4) as usize;
                let esperado = if x < 2 { 0 } else { 255 };
                assert_eq!(mini[i], esperado, "píxel ({x},{y})");
                assert_eq!(mini[i + 1], esperado);
                assert_eq!(mini[i + 2], esperado);
                assert_eq!(mini[i + 3], 255);
            }
        }
    }

    #[test]
    fn recorte_descarta_marco_invisible() {
        let ventana = RECT { left: 100, top: 100, right: 1100, bottom: 700 };
        let borde = RECT { left: 107, top: 107, right: 1093, bottom: 693 };
        assert_eq!(recorte(&ventana, &borde, 1000, 600), (7, 7, 986, 586));
        // Borde fuera del bitmap: se recorta a lo que cabe.
        let raro = RECT { left: 0, top: 0, right: 5000, bottom: 5000 };
        assert_eq!(recorte(&ventana, &raro, 1000, 600), (0, 0, 1000, 600));
        // Borde vacío o invertido: se usa la ventana entera.
        let vacio = RECT { left: 300, top: 300, right: 300, bottom: 300 };
        assert_eq!(recorte(&ventana, &vacio, 1000, 600), (0, 0, 1000, 600));
    }

    #[test]
    fn es_negra_solo_si_todos_los_rgb_son_cero() {
        let negra = vec![0u8; 16];
        assert!(es_negra(&negra));
        let mut casi = vec![0u8; 16];
        casi[9] = 1;
        assert!(!es_negra(&casi));
    }

    #[test]
    fn pantalla_fisica_permonitorv2_y_area() {
        let _g = preparar();
        let hmon = monitor_primario();
        let rect = rect_monitor(hmon).expect("rect del monitor primario");
        let ancho = (rect.right - rect.left) as u32;
        let alto = (rect.bottom - rect.top) as u32;

        // Ventana propia encima del resto: garantiza píxeles claros en pantalla
        // aunque otra aplicación cubra el escritorio con una superficie negra.
        let v = crear_ventana(w!("EDIT"), w!("Prueba pantalla"), WS_OVERLAPPEDWINDOW | WS_VISIBLE);
        unsafe {
            let _ = SetWindowPos(
                v.0,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
            );
        }
        bombear(150);
        let mut vr = RECT::default();
        unsafe { GetWindowRect(v.0, &mut vr).unwrap() };
        let vx = (vr.left - rect.left + 30) as u32;
        let vy = (vr.top - rect.top + 40) as u32;

        // Con max igual al monitor la imagen sale a resolución física completa.
        let completa = de_pantalla(hmon, (ancho, alto)).expect("captura de pantalla");
        assert_eq!((completa.ancho, completa.alto), (ancho, alto));
        assert_eq!(completa.rgba.len(), ancho as usize * alto as usize * 4);
        assert!(completa.rgba.as_chunks::<4>().0.iter().all(|p| p[3] == 255));
        assert!(!es_negra(&completa.rgba));

        let mini = de_pantalla(hmon, (320, 320)).expect("miniatura de pantalla");
        assert_eq!((mini.ancho, mini.alto), dimensiones_destino(ancho, alto, (320, 320)).unwrap());
        assert_eq!(mini.rgba.len(), mini.ancho as usize * mini.alto as usize * 4);
        assert!(!es_negra(&mini.rgba));

        // El área sobre la ventana propia debe recoger su fondo claro.
        let sobre_ventana = de_area(hmon, vx, vy, 80, 40, (80, 40)).expect("área de ventana");
        assert_eq!((sobre_ventana.ancho, sobre_ventana.alto), (80, 40));
        assert!(!es_negra(&sobre_ventana.rgba), "BitBlt debe leer píxeles reales del escritorio");

        // Área relativa al monitor, con y sin reducción.
        let area = de_area(hmon, 10, 10, 200, 100, (200, 100)).expect("área");
        assert_eq!((area.ancho, area.alto), (200, 100));
        let area_mini = de_area(hmon, 10, 10, 200, 100, (50, 50)).expect("área reducida");
        assert_eq!((area_mini.ancho, area_mini.alto), (50, 25));
        // Recorte al borde del monitor.
        let borde = de_area(hmon, ancho - 100, alto - 50, 500, 500, (1000, 1000)).expect("borde");
        assert_eq!((borde.ancho, borde.alto), (100, 50));
        // Fuera del monitor o tamaños nulos.
        assert!(de_area(hmon, ancho, 0, 10, 10, (10, 10)).is_none());
        assert!(de_area(hmon, 0, 0, 0, 10, (10, 10)).is_none());
        assert!(de_area(hmon, 0, 0, 10, 10, (0, 10)).is_none());
        assert!(de_pantalla(0, (100, 100)).is_none());
        assert!(de_pantalla(123456, (100, 100)).is_none());
        drop(v);
    }

    #[test]
    fn ventana_recorta_marco_respeta_max_y_no_amplia() {
        let _g = preparar();
        let v = crear_ventana(w!("EDIT"), w!("Prueba de miniatura"), WS_OVERLAPPEDWINDOW | WS_VISIBLE);
        bombear(150);
        let hwnd = v.0.0 as isize;

        let mut rect = RECT::default();
        unsafe { GetWindowRect(v.0, &mut rect).unwrap() };
        let ancho_ventana = (rect.right - rect.left) as u32;
        let alto_ventana = (rect.bottom - rect.top) as u32;

        // Sin ampliar: el tamaño debe ser el marco visible de DWM, menor que GetWindowRect.
        let completa = de_ventana(hwnd, (5000, 5000)).expect("captura de ventana");
        let mut ext = RECT::default();
        let hay_ext = unsafe {
            DwmGetWindowAttribute(
                v.0,
                DWMWA_EXTENDED_FRAME_BOUNDS,
                (&mut ext as *mut RECT).cast::<c_void>(),
                size_of::<RECT>() as u32,
            )
            .is_ok()
        };
        if hay_ext {
            let ancho_visible = (ext.right - ext.left) as u32;
            let alto_visible = (ext.bottom - ext.top) as u32;
            assert_eq!((completa.ancho, completa.alto), (ancho_visible, alto_visible));
            assert!(completa.ancho < ancho_ventana && completa.alto < alto_ventana,
                "el marco invisible debe recortarse: visible {}x{}, ventana {}x{}",
                completa.ancho, completa.alto, ancho_ventana, alto_ventana);
        } else {
            assert_eq!((completa.ancho, completa.alto), (ancho_ventana, alto_ventana));
        }
        assert!(completa.rgba.as_chunks::<4>().0.iter().all(|p| p[3] == 255));
        assert!(!es_negra(&completa.rgba));

        let mini = de_ventana(hwnd, (120, 120)).expect("miniatura de ventana");
        assert_eq!(
            (mini.ancho, mini.alto),
            dimensiones_destino(completa.ancho, completa.alto, (120, 120)).unwrap()
        );
        assert_eq!(mini.rgba.len(), mini.ancho as usize * mini.alto as usize * 4);

        // Ventana minimizada, nula o inexistente.
        unsafe {
            let _ = ShowWindow(v.0, SW_MINIMIZE);
        }
        assert!(de_ventana(hwnd, (120, 120)).is_none());
        assert!(de_ventana(0, (120, 120)).is_none());
        assert!(de_ventana(0x7fff_ffff, (120, 120)).is_none());
    }

    #[test]
    fn ventana_negra_devuelve_none() {
        let _g = preparar();
        registrar_clase(w!("MiniaturaNegraPrueba05"));
        // Popup sin fondo ni pintura: el DIB se queda a ceros y debe descartarse.
        let v = crear_ventana(w!("MiniaturaNegraPrueba05"), w!("negra"), WS_POPUP | WS_VISIBLE);
        bombear(80);
        assert!(de_ventana(v.0.0 as isize, (100, 100)).is_none());
    }

    #[test]
    fn ventana_colgada_no_bloquea() {
        let _g = preparar();
        let (tx, rx) = std::sync::mpsc::channel::<isize>();
        let (cerrar_tx, cerrar_rx) = std::sync::mpsc::channel::<()>();
        let hilo = std::thread::spawn(move || {
            registrar_clase(w!("MiniaturaColgadaPrueba05"));
            unsafe {
                let hwnd = CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    w!("MiniaturaColgadaPrueba05"),
                    w!("colgada"),
                    WS_POPUP | WS_VISIBLE,
                    40, 40, 300, 200, None, None, None, None,
                )
                .unwrap();
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                tx.send(hwnd.0 as isize).unwrap();
                // No bombea mensajes: Windows la marcará como colgada a los ~5 s.
                let _ = cerrar_rx.recv_timeout(Duration::from_secs(15));
                let _ = DestroyWindow(hwnd);
            }
        });
        let hwnd = rx.recv_timeout(Duration::from_secs(5)).expect("ventana del hilo");
        let limite = Instant::now() + Duration::from_secs(10);
        while Instant::now() < limite
            && !unsafe { IsHungAppWindow(HWND(hwnd as *mut c_void)).as_bool() }
        {
            std::thread::sleep(Duration::from_millis(100));
        }
        let colgada = unsafe { IsHungAppWindow(HWND(hwnd as *mut c_void)).as_bool() };
        if !colgada {
            let _ = cerrar_tx.send(());
            let _ = hilo.join();
            panic!("IsHungAppWindow no marcó la ventana como colgada en 10 s");
        }
        let inicio = Instant::now();
        let resultado = de_ventana(hwnd, (160, 120));
        let transcurrido = inicio.elapsed();
        let _ = cerrar_tx.send(());
        let _ = hilo.join();
        assert!(resultado.is_none());
        assert!(transcurrido < Duration::from_millis(100), "de_ventana tardó {transcurrido:?}");
    }

    #[test]
    fn sin_fugas_gdi_en_300_capturas_y_errores() {
        let _g = preparar();
        let hmon = monitor_primario();
        let v = crear_ventana(w!("EDIT"), w!("Fugas GDI"), WS_OVERLAPPEDWINDOW | WS_VISIBLE);
        bombear(120);

        // Ventana popup negra: recorre la salida por error después de crear el DIB.
        registrar_clase(w!("MiniaturaFugaNegra05"));
        let negra = crear_ventana(w!("MiniaturaFugaNegra05"), w!("negra"), WS_POPUP | WS_VISIBLE);
        bombear(80);

        // Calentamiento: primeras llamadas crean cachés del sistema ajenas al módulo.
        for _ in 0..3 {
            assert!(de_pantalla(hmon, (160, 90)).is_some());
            assert!(de_area(hmon, 0, 0, 100, 100, (50, 50)).is_some());
            assert!(de_ventana(v.0.0 as isize, (160, 90)).is_some());
            assert!(de_ventana(negra.0.0 as isize, (160, 90)).is_none());
            assert!(de_pantalla(0, (160, 90)).is_none());
        }

        let antes = unsafe { GetGuiResources(GetCurrentProcess(), GR_GDIOBJECTS) };
        for i in 0..300 {
            // La ventana es de este hilo: si no se bombean mensajes durante 5 s,
            // Windows la marca como colgada y de_ventana devolvería None.
            soltar_mensajes();
            match i % 4 {
                0 => assert!(de_pantalla(hmon, (160, 90)).is_some()),
                1 => assert!(de_area(hmon, 0, 0, 200, 100, (80, 80)).is_some()),
                2 => assert!(de_ventana(v.0.0 as isize, (160, 90)).is_some()),
                _ => assert!(de_ventana(negra.0.0 as isize, (160, 90)).is_none()),
            }
            // Salidas por error sin llegar a crear objetos o con ellos ya creados.
            assert!(de_pantalla(0, (160, 90)).is_none());
            assert!(de_area(hmon, 1_000_000, 0, 10, 10, (10, 10)).is_none());
            assert!(de_ventana(0, (160, 90)).is_none());
        }
        let despues = unsafe { GetGuiResources(GetCurrentProcess(), GR_GDIOBJECTS) };
        assert!(
            despues <= antes,
            "fuga de objetos GDI: antes {antes}, después {despues}"
        );
    }

    fn carpeta_temporal(nombre: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "simplerec-05-{}-{}",
            std::process::id(),
            nombre
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("crear carpeta temporal");
        dir
    }

    #[test]
    fn de_video_miniatura_real_sin_icono() {
        let _g = preparar();
        let dir = carpeta_temporal("video");

        // PNG real de 80x40.
        let png = dir.join("muestra.png");
        let img = Imagen {
            ancho: 80,
            alto: 40,
            rgba: rgba_de(80, 40, |x, _| {
                if x < 40 { [220, 30, 30, 255] } else { [20, 60, 220, 255] }
            }),
        };
        png_miniatura(&png, &img);
        let mini = de_video(&png, (160, 160)).expect("miniatura de png");
        assert!(mini.ancho > 0 && mini.alto > 0);
        assert!(mini.ancho <= 160 && mini.alto <= 160);
        assert!(mini.rgba.as_chunks::<4>().0.iter().all(|p| p[3] == 255));
        assert!(!es_negra(&mini.rgba));
        println!("png 80x40 con max 160 -> {}x{}", mini.ancho, mini.alto);
        // Nunca amplía: con max pequeño reduce y conserva proporción.
        let peque = de_video(&png, (40, 40)).expect("miniatura reducida de png");
        assert!(peque.ancho <= 40 && peque.alto <= 40);
        println!("png 80x40 con max 40 -> {}x{}", peque.ancho, peque.alto);

        // Un .txt no tiene miniatura real: no debe devolver el icono.
        let txt = dir.join("notas.txt");
        std::fs::write(&txt, "sin miniatura").unwrap();
        assert!(de_video(&txt, (160, 160)).is_none());
        // Ruta inexistente o max nulo.
        assert!(de_video(&dir.join("no-existe.png"), (160, 160)).is_none());
        assert!(de_video(&png, (160, 0)).is_none());

        // Vídeo mp4 real si hay ffmpeg en el PATH.
        let mp4 = dir.join("prueba.mp4");
        let estado = std::process::Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", "testsrc2=size=320x180:rate=10:duration=1"])
            .args(["-pix_fmt", "yuv420p"])
            .arg(&mp4)
            .status();
        if let Ok(estado) = estado && estado.success() {
            let mini_video = de_video(&mp4, (160, 160)).expect("miniatura de mp4");
            assert!(mini_video.ancho > 0 && mini_video.alto > 0);
            assert!(mini_video.ancho <= 160 && mini_video.alto <= 160);
            assert!(!es_negra(&mini_video.rgba));
            println!("mp4 320x180 con max 160 -> {}x{}", mini_video.ancho, mini_video.alto);
        } else {
            println!("ffmpeg no disponible: no se probó mp4");
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn guarda_png_de_pantalla_y_cinco_ventanas_y_mide_tiempo() {
        let _g = preparar();
        let hmon = monitor_primario();
        let rect = rect_monitor(hmon).expect("monitor primario");
        let ancho = (rect.right - rect.left) as u32;
        let alto = (rect.bottom - rect.top) as u32;
        let manifiesto = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let salida = if manifiesto.ends_with("target-w/05") || manifiesto.ends_with("target-w\\05") {
            manifiesto.join("salida")
        } else {
            // Compilado desde crates/app: el proyecto queda dos niveles arriba.
            manifiesto.join("../../target-w/05/salida")
        };
        std::fs::create_dir_all(&salida).expect("carpeta de salida");

        // Pantalla: 10 capturas a tamaño completo (1080p si el monitor lo es).
        let mut tiempos = Vec::new();
        let mut pantalla = None;
        for _ in 0..10 {
            let inicio = Instant::now();
            let img = de_pantalla(hmon, (ancho, alto)).expect("pantalla");
            tiempos.push(inicio.elapsed());
            pantalla = Some(img);
        }
        let pantalla = pantalla.unwrap();
        png_miniatura(&salida.join("pantalla.png"), &pantalla);
        let media = tiempos.iter().sum::<Duration>() / tiempos.len() as u32;
        let maximo = tiempos.iter().max().unwrap();
        // Miniatura reducida de la misma pantalla, como la que usa la interfaz.
        let mut tiempos_mini = Vec::new();
        let mut mini = None;
        for _ in 0..10 {
            let inicio = Instant::now();
            let img = de_pantalla(hmon, (480, 270)).expect("miniatura pantalla");
            tiempos_mini.push(inicio.elapsed());
            mini = Some(img);
        }
        let mini = mini.unwrap();
        png_miniatura(&salida.join("pantalla_miniatura.png"), &mini);
        let media_mini = tiempos_mini.iter().sum::<Duration>() / tiempos_mini.len() as u32;
        let maximo_mini = tiempos_mini.iter().max().unwrap();
        let perfil = if cfg!(debug_assertions) { "debug" } else { "release" };
        println!(
            "pantalla {}x{} ({perfil}): completa media {:.2} ms / máx {:.2} ms; miniatura {}x{} media {:.2} ms / máx {:.2} ms",
            ancho, alto, media.as_secs_f64() * 1000.0, maximo.as_secs_f64() * 1000.0,
            mini.ancho, mini.alto,
            media_mini.as_secs_f64() * 1000.0, maximo_mini.as_secs_f64() * 1000.0,
        );
        if !cfg!(debug_assertions) {
            assert!(
                media < Duration::from_millis(60),
                "objetivo < 60 ms por pantalla 1080p en release; media {:.2} ms",
                media.as_secs_f64() * 1000.0
            );
            assert!(
                media_mini < Duration::from_millis(60),
                "objetivo < 60 ms por miniatura 1080p en release; media {:.2} ms",
                media_mini.as_secs_f64() * 1000.0
            );
        }

        // 5 ventanas reales visibles del escritorio.
        let mut candidatas: Vec<isize> = Vec::new();
        unsafe extern "system" fn enumerar(hwnd: HWND, lparam: LPARAM) -> BOOL {
            use windows::Win32::UI::WindowsAndMessaging::{
                GetClassNameW, GetWindowLongW, IsWindowVisible, GWL_EXSTYLE, WS_EX_TOOLWINDOW,
            };
            if !unsafe { IsWindowVisible(hwnd).as_bool() } {
                return BOOL(1);
            }
            let estilo = unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) } as u32;
            if estilo & WS_EX_TOOLWINDOW.0 != 0 {
                return BOOL(1);
            }
            let mut clase = [0u16; 256];
            let nc = unsafe { GetClassNameW(hwnd, &mut clase) };
            let clase = String::from_utf16_lossy(&clase[..nc.max(0) as usize]);
            // El escritorio (Progman/WorkerW) no es una ventana elegible.
            if clase == "Progman" || clase == "WorkerW" {
                return BOOL(1);
            }
            let mut titulo = [0u16; 256];
            let n = unsafe {
                windows::Win32::UI::WindowsAndMessaging::GetWindowTextW(hwnd, &mut titulo)
            };
            if n > 0 {
                let lista = lparam.0 as *mut Vec<isize>;
                unsafe { (*lista).push(hwnd.0 as isize) };
            }
            BOOL(1)
        }
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::EnumWindows(
                Some(enumerar),
                LPARAM((&mut candidatas as *mut Vec<isize>) as isize),
            );
        }
        let mut guardadas = 0;
        let mut titulos: Vec<String> = Vec::new();
        for (i, &hwnd) in candidatas.iter().enumerate() {
            if guardadas >= 5 {
                break;
            }
            let mut buf = [0u16; 256];
            let n = unsafe {
                windows::Win32::UI::WindowsAndMessaging::GetWindowTextW(
                    HWND(hwnd as *mut c_void),
                    &mut buf,
                )
            };
            let titulo = String::from_utf16_lossy(&buf[..n.max(0) as usize]);
            if titulos.contains(&titulo) {
                continue;
            }
            let inicio = Instant::now();
            if let Some(img) = de_ventana(hwnd, (480, 270)) {
                let transcurrido = inicio.elapsed();
                guardadas += 1;
                titulos.push(titulo.clone());
                let nombre = format!("ventana_{guardadas}.png");
                png_miniatura(&salida.join(&nombre), &img);
                println!(
                    "ventana {guardadas} (índice {i}): {titulo:?} -> {}x{} en {:.2} ms ({nombre})",
                    img.ancho, img.alto, transcurrido.as_secs_f64() * 1000.0
                );
            }
        }
        // Si el escritorio tiene menos de 5 ventanas capturables, se completan con
        // ventanas reales propias para que la prueba sea reproducible.
        let mut respaldos: Vec<VentanaPrueba> = Vec::new();
        let mut intento = 0;
        while guardadas < 5 {
            intento += 1;
            let titulo: Vec<u16> = format!("Ventana de prueba {intento}")
                .encode_utf16()
                .chain(Some(0))
                .collect();
            let v = crear_ventana(
                w!("EDIT"),
                PCWSTR(titulo.as_ptr()),
                WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            );
            bombear(120);
            let inicio = Instant::now();
            let img = de_ventana(v.0.0 as isize, (480, 270)).expect("ventana de respaldo");
            let transcurrido = inicio.elapsed();
            guardadas += 1;
            let nombre = format!("ventana_{guardadas}.png");
            png_miniatura(&salida.join(&nombre), &img);
            println!(
                "ventana {guardadas} (propia): \"Ventana de prueba {intento}\" -> {}x{} en {:.2} ms ({nombre})",
                img.ancho, img.alto, transcurrido.as_secs_f64() * 1000.0
            );
            respaldos.push(v);
        }
        println!(
            "ventanas guardadas: {guardadas} ({} del escritorio de {} candidatas)",
            guardadas - respaldos.len(),
            candidatas.len()
        );
        assert_eq!(guardadas, 5);
    }
}
