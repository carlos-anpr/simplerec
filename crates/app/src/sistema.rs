//! Lo que se le pide a Windows desde la interfaz: ventanas, portapapeles y papelera.

use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use slint::winit_030::{WinitWindowAccessor, winit};
use windows::Win32::Foundation::{COLORREF, HANDLE, HWND, POINT, RECT};
use windows::Win32::Graphics::Dwm::{
    DWMWA_BORDER_COLOR, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTONULL, MONITORINFO, MonitorFromPoint, MonitorFromWindow,
};
use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GMEM_ZEROINIT, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::System::Ole::CF_HDROP;
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Shell::{DROPFILES, FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FOF_WANTNUKEWARNING, SHFILEOPSTRUCTW, SHFileOperationW};
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, SM_REMOTESESSION,
    GWL_EXSTYLE, GetWindowLongPtrW, GetWindowThreadProcessId, SetForegroundWindow, SetWindowLongPtrW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
};

pub fn hwnd(ventana: &slint::Window) -> Option<HWND> {
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    ventana.with_winit_window(|w| match w.window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(h) => Some(HWND(h.hwnd.get() as _)),
        _ => None,
    })?
}

/// Esquinas y sombra de Windows 11 en una ventana sin marco; en Windows 10 no hace nada.
pub fn vestir(ventana: &slint::Window, oscuro: bool) {
    let Some(h) = hwnd(ventana) else { return };
    let esquinas = DWMWCP_ROUND;
    let borde = COLORREF(if oscuro { 0x003A3633 } else { 0x00C8CDD0 });
    unsafe {
        let _ = DwmSetWindowAttribute(h, DWMWA_WINDOW_CORNER_PREFERENCE, &raw const esquinas as _, 4);
        let _ = DwmSetWindowAttribute(h, DWMWA_BORDER_COLOR, &raw const borde as _, 4);
    }
}

/// La barra no le quita el foco a la aplicación que se está grabando, ni sale en Alt+Tab.
pub fn no_activar(ventana: &slint::Window) {
    let Some(h) = hwnd(ventana) else { return };
    unsafe {
        let estilo = GetWindowLongPtrW(h, GWL_EXSTYLE);
        SetWindowLongPtrW(h, GWL_EXSTYLE, estilo | (WS_EX_NOACTIVATE.0 | WS_EX_TOOLWINDOW.0) as isize);
    }
}

/// Lo busca el instalador (`AppMutex`) para no actualizar el programa mientras graba. Windows lo
/// suelta al terminar el proceso.
pub fn marcar_abierta() {
    let _ = unsafe { CreateMutexW(None, false, windows::core::w!("SimpleRec-abierta")) };
}

pub fn sesion_remota() -> bool {
    unsafe { GetSystemMetrics(SM_REMOTESESSION) != 0 }
}

/// Fuera de las capturas o dentro. El motor la deja dentro donde, si no, nadie la vería.
pub fn ocultar_en_capturas(ventana: &slint::Window, ocultar: bool) {
    if let Some(h) = hwnd(ventana) {
        simplerec_engine::sys::exclude_from_capture(h.0 as isize, ocultar);
    }
}

pub fn al_frente(ventana: &slint::Window) {
    if let Some(h) = hwnd(ventana) {
        let _ = unsafe { SetForegroundWindow(h) };
    }
}

pub fn arrastrar(ventana: &slint::Window) {
    ventana.with_winit_window(|w| {
        let _ = w.drag_window();
    });
}

pub fn es_nuestra(ventana: isize) -> bool {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(HWND(ventana as _), Some(&mut pid)) };
    pid == std::process::id()
}

pub fn monitor_de_ventana(ventana: isize) -> isize {
    unsafe { MonitorFromWindow(HWND(ventana as _), MONITOR_DEFAULTTONEAREST) }.0 as isize
}

/// Zona de trabajo (sin la barra de tareas) de un monitor, en píxeles físicos: x, y, ancho, alto.
pub fn zona_de_trabajo(monitor: isize) -> Option<(i32, i32, i32, i32)> {
    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    unsafe { GetMonitorInfoW(HMONITOR(monitor as _), &mut info) }.ok().ok()?;
    let RECT { left, top, right, bottom } = info.rcWork;
    Some((left, top, right - left, bottom - top))
}

/// Si el centro de una ventana de ese tamaño, puesta ahí, cae en algún monitor conectado.
pub fn se_veria((x, y): (i32, i32), (ancho, alto): (i32, i32)) -> bool {
    !unsafe { MonitorFromPoint(POINT { x: x + ancho / 2, y: y + alto / 2 }, MONITOR_DEFAULTTONULL) }.is_invalid()
}

pub fn ahora() -> [u32; 6] {
    let t = unsafe { GetLocalTime() };
    [t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond].map(u32::from)
}

/// Copia el archivo al portapapeles, como «Copiar» en el Explorador.
pub fn copiar_archivo(ruta: &Path) -> Result<(), String> {
    let nombre: Vec<u16> = ruta.as_os_str().encode_wide().chain([0, 0]).collect();
    let cabecera = size_of::<DROPFILES>();
    let fallo = |e: windows::core::Error| format!("No se pudo copiar: {}", e.message());
    unsafe {
        let memoria = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, cabecera + nombre.len() * 2).map_err(fallo)?;
        let p = GlobalLock(memoria).cast::<u8>();
        if p.is_null() {
            return Err("No se pudo copiar: falta memoria".into());
        }
        p.cast::<DROPFILES>().write_unaligned(DROPFILES { pFiles: cabecera as u32, fWide: true.into(), ..Default::default() });
        std::ptr::copy_nonoverlapping(nombre.as_ptr().cast::<u8>(), p.add(cabecera), nombre.len() * 2);
        let _ = GlobalUnlock(memoria);
        OpenClipboard(None).map_err(fallo)?;
        // A partir de aquí la memoria es del portapapeles.
        let hecho = EmptyClipboard().and_then(|()| SetClipboardData(CF_HDROP.0.into(), Some(HANDLE(memoria.0))).map(drop));
        let _ = CloseClipboard();
        hecho.map_err(fallo)
    }
}

pub fn a_la_papelera(ruta: &Path) -> Result<(), String> {
    let origen: Vec<u16> = ruta.as_os_str().encode_wide().chain([0, 0]).collect();
    let mut orden = SHFILEOPSTRUCTW {
        wFunc: FO_DELETE,
        pFrom: windows::core::PCWSTR(origen.as_ptr()),
        // Donde no hay papelera (una carpeta de red), Windows pregunta antes de borrar del todo.
        fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_NOERRORUI | FOF_SILENT | FOF_WANTNUKEWARNING).0 as u16,
        ..Default::default()
    };
    let codigo = unsafe { SHFileOperationW(&mut orden) };
    if codigo == 0 && !ruta.exists() {
        Ok(())
    } else if orden.fAnyOperationsAborted.as_bool() {
        Err("No se ha borrado la grabación".into())
    } else { Err(format!("No se pudo mover a la papelera (código {codigo})")) }
}
