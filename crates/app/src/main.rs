#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod ajustes;
mod atajos;
mod control;
mod formato;
mod miniaturas;
mod sistema;

#[allow(clippy::all)]
mod ui {
    slint::include_modules!();
}

use std::path::PathBuf;
use std::sync::Arc;

use slint::winit_030::winit::platform::windows::WindowAttributesExtWindows;

/// `--datos CARPETA`: ajustes y estado aparte, para probar sin tocar los del usuario.
fn carpeta_de_datos() -> PathBuf {
    let mut args = std::env::args_os().skip(1);
    while let Some(a) = args.next() {
        if a == "--datos"
            && let Some(dir) = args.next()
        {
            return dir.into();
        }
    }
    dirs::config_dir().unwrap_or_else(std::env::temp_dir).join("SimpleRec")
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let datos = carpeta_de_datos();
    let mostrar = Arc::new(|| control::en_ui(|c| c.mostrar_principal()));
    if !simplerec_engine::sys::single_instance("SimpleRec-instancia", mostrar) {
        return Ok(());
    }
    sistema::marcar_abierta();
    simplerec_engine::set_state_dir(datos.clone());

    // La barra y el selector de área nacen ya fuera de las capturas y de la barra de tareas.
    slint::BackendSelector::new()
        .backend_name("winit".into())
        .renderer_name("femtovg".into())
        .with_winit_window_attributes_hook(|a| {
            if !control::creando_auxiliar() {
                return a;
            }
            // En un escritorio remoto, lo que no sale en las capturas no lo ve nadie.
            a.with_content_protected(!sistema::sesion_remota()).with_skip_taskbar(true).with_active(false)
        })
        .select()?;

    let control = control::Control::nuevo(datos)?;
    control.arrancar();
    slint::run_event_loop_until_quit()?;
    control.terminar();
    Ok(())
}
