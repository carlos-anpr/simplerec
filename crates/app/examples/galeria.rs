//! Galería visual e interactiva de SimpleRec.
//!
//! Uso:
//! - `cargo run -- --captura CARPETA` guarda PNGs de cada estado en claro y oscuro.
//! - `cargo run -- --vista inicio|ventanas|area|ajustes|fin|barra|barra-pausa|selector [--claro]`
//!   abre esa vista de forma interactiva.

slint::include_modules!();

use slint::winit_030::winit::{self, platform::windows::WindowAttributesExtWindows};
use slint::{ComponentHandle, Image, Model, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, VecModel};
use std::cell::RefCell;
use std::fs::{self, File};
use std::io::BufWriter;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

/// Genera una miniatura realista (escritorio / editor de código / navegador) sin dependencias externas.
fn generar_miniatura(ancho: u32, alto: u32, variante: u8) -> Image {
    let mut buf = SharedPixelBuffer::<Rgba8Pixel>::new(ancho, alto);
    let pix = buf.make_mut_slice();

    let (bg_r, bg_g, bg_b, ac_r, ac_g, ac_b) = match variante % 4 {
        0 => (26u8, 29, 36, 255, 90, 79),    // Editor oscuro + coral
        1 => (240u8, 238, 234, 48, 118, 210), // Documento claro + azul
        2 => (24u8, 34, 32, 52, 199, 123),    // Terminal / gráfico verde
        _ => (35u8, 30, 28, 245, 165, 36),    // Presentación cálida
    };

    for y in 0..alto {
        for x in 0..ancho {
            let idx = (y * ancho + x) as usize;
            // Gradiente sutil de fondo
            let t = y as f32 / alto.max(1) as f32;
            let mut r = (bg_r as f32 * (1.0 - 0.18 * t)) as u8;
            let mut g = (bg_g as f32 * (1.0 - 0.18 * t)) as u8;
            let mut b = (bg_b as f32 * (1.0 - 0.18 * t)) as u8;

            // Barra superior de ventana simulada
            if y < alto / 10 {
                r = r.saturating_sub(10);
                g = g.saturating_sub(10);
                b = b.saturating_sub(10);
            }

            // Panel lateral simulado
            if y >= alto / 10 && x < ancho / 5 {
                r = r.saturating_add(6);
                g = g.saturating_add(6);
                b = b.saturating_add(6);
            }

            // Líneas de código / contenido simuladas
            let linea_y = y.saturating_sub(alto / 6);
            if y >= alto / 6 && y < alto * 5 / 6 && x >= ancho / 4 {
                let row = linea_y / 14;
                let in_bar = (linea_y % 14) < 6;
                let bar_len = ((row * 53 + variante as u32 * 31) % (ancho / 2)) + ancho / 6;
                if in_bar && x < (ancho / 4 + bar_len).min(ancho - 16) {
                    if row % 4 == 0 && x < ancho / 4 + 34 {
                        r = ac_r;
                        g = ac_g;
                        b = ac_b;
                    } else if bg_r > 128 {
                        r = 110;
                        g = 114;
                        b = 122;
                    } else {
                        r = 148;
                        g = 152;
                        b = 160;
                    }
                }
            }

            pix[idx] = Rgba8Pixel { r, g, b, a: 255 };
        }
    }

    Image::from_rgba8(buf)
}

fn guardar_png(ruta: &Path, img: &SharedPixelBuffer<Rgba8Pixel>) -> Result<(), String> {
    if let Some(p) = ruta.parent() {
        fs::create_dir_all(p).map_err(|e| format!("mkdir {}: {e}", p.display()))?;
    }
    let f = File::create(ruta).map_err(|e| format!("crear {}: {e}", ruta.display()))?;
    let w = BufWriter::new(f);
    let mut enc = png::Encoder::new(w, img.width(), img.height());
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let mut writer = enc
        .write_header()
        .map_err(|e| format!("header {}: {e}", ruta.display()))?;
    writer
        .write_image_data(img.as_bytes())
        .map_err(|e| format!("datos {}: {e}", ruta.display()))?;
    Ok(())
}

fn pantallas_base(varias: bool) -> ModelRc<Fuente> {
    let mut lista = vec![Fuente {
        nombre: "Pantalla 1 · Principal".into(),
        detalle: "1920 × 1080 · 60 Hz".into(),
        miniatura: generar_miniatura(384, 216, 0),
        con_miniatura: true,
    }];
    if varias {
        lista.push(Fuente {
            nombre: "Pantalla 2 · Dell UltraSharp U2723QE (Lateral derecho)".into(),
            detalle: "3840 × 2160 · 60 Hz".into(),
            miniatura: generar_miniatura(384, 216, 1),
            con_miniatura: true,
        });
        lista.push(Fuente {
            nombre: "Pantalla 3 · Portátil integrado".into(),
            detalle: "1920 × 1080 · 60 Hz".into(),
            miniatura: generar_miniatura(384, 216, 2),
            con_miniatura: true,
        });
    }
    ModelRc::new(VecModel::from(lista))
}

fn ventanas_base(cantidad: usize) -> ModelRc<Fuente> {
    let ejemplos = [
        (
            "Visual Studio Code — crates/app/ui/vista-inicio.slint (simplerec)",
            "Code.exe · 1920 × 1040",
        ),
        (
            "Documentación oficial de Slint 1.19 — Mozilla Firefox",
            "firefox.exe · 1600 × 980",
        ),
        (
            "Terminal de Windows — PowerShell 7 (C:\\Proyectos\\tutorial)",
            "WindowsTerminal.exe · 1280 × 720",
        ),
        (
            "Figma — Sistema de diseño SimpleRec v2 (Borrador definitivo muy largo para probar elipsis)",
            "Figma.exe · 1920 × 1040",
        ),
        (
            "Explorador de archivos — Grabaciones de tutoriales",
            "explorer.exe · 1100 × 680",
        ),
    ];

    let mut lista = Vec::with_capacity(cantidad);
    for i in 0..cantidad {
        let (nombre, detalle) = ejemplos[i % ejemplos.len()];
        let titulo = if i < ejemplos.len() {
            nombre.to_string()
        } else {
            format!("{nombre} ({})", i + 1)
        };
        lista.push(Fuente {
            nombre: titulo.into(),
            detalle: detalle.into(),
            miniatura: generar_miniatura(256, 144, (i % 4) as u8),
            con_miniatura: i % 7 != 6,
        });
    }
    ModelRc::new(VecModel::from(lista))
}

fn atajos_base(con_error: bool) -> ModelRc<Atajo> {
    ModelRc::new(VecModel::from(vec![
        Atajo {
            accion: "Grabar o parar".into(),
            teclas: "Ctrl + Alt + R".into(),
            error: "".into(),
        },
        Atajo {
            accion: "Pausar o reanudar".into(),
            teclas: "Ctrl + Alt + P".into(),
            error: if con_error {
                "Esa combinación ya está en uso por otra aplicación de Windows.".into()
            } else {
                "".into()
            },
        },
        Atajo {
            accion: "Silenciar micrófono".into(),
            teclas: "Ctrl + Alt + M".into(),
            error: "".into(),
        },
        Atajo {
            accion: "Mostrar u ocultar la barra".into(),
            teclas: "".into(),
            error: "".into(),
        },
    ]))
}

fn poblar_base(v: &VentanaPrincipal, oscuro: bool) {
    let estado = v.global::<Estado>();
    estado.set_tema_oscuro(oscuro);
    estado.set_vista(Vista::Inicio);
    estado.set_fase(Fase::Reposo);
    estado.set_tiempo("04:18".into());
    estado.set_cuenta(3);
    estado.set_nivel_mic(0.62);
    estado.set_nivel_sistema(0.34);
    estado.set_mic_silenciado(false);
    estado.set_error_mic("".into());
    estado.set_error_sistema("".into());
    estado.set_aviso("".into());
    estado.set_aviso_es_error(false);
    estado.set_espacio("Caben unas 14 h".into());
    estado.set_resumen_video("1080p · 30 fps · Alta · H.264".into());
    estado.set_resultado(Resultado {
        nombre: "Tutorial-instalacion-rust-windows".into(),
        carpeta: "C:\\Users\\Ana\\Videos\\SimpleRec".into(),
        duracion: "04:18".into(),
        tamano: "32,4 MB".into(),
        video: "1080p · 30 fps · MP4".into(),
        miniatura: generar_miniatura(480, 270, 0),
        con_miniatura: true,
        aviso: "".into(),
    });

    let fuentes = v.global::<Fuentes>();
    fuentes.set_tipo(TipoFuente::Pantalla);
    fuentes.set_pantallas(pantallas_base(false));
    fuentes.set_ventanas(ventanas_base(1));
    fuentes.set_pantalla(0);
    fuentes.set_ventana(0);
    fuentes.set_area("".into());
    fuentes.set_area_miniatura(generar_miniatura(384, 216, 3));
    fuentes.set_cargando(false);

    let ajustes = v.global::<Ajustes>();
    ajustes.set_seccion(SeccionAjustes::Video);
    ajustes.set_resolucion(2);
    ajustes.set_fps(30);
    ajustes.set_calidad(1);
    ajustes.set_codec(0);
    ajustes.set_hardware(true);
    ajustes.set_hevc_disponible(false);
    ajustes.set_codificador("NVENC".into());
    ajustes.set_cursor(true);
    ajustes.set_cuenta_atras(3);
    ajustes.set_mic(true);
    ajustes.set_sistema(true);
    ajustes.set_volumen_mic(1.0);
    ajustes.set_volumen_sistema(0.85);
    ajustes.set_reducir_ruido(true);
    ajustes.set_pistas_separadas(false);
    ajustes.set_microfonos(ModelRc::new(VecModel::from(vec![
        SharedString::from("Predeterminado"),
        SharedString::from("Shure MV7 USB Podcast Microphone (Entrada de voz principal)"),
        SharedString::from("Micrófono integrado de la cámara web Logitech Brio"),
    ])));
    ajustes.set_microfono(1);
    ajustes.set_salidas(ModelRc::new(VecModel::from(vec![
        SharedString::from("Predeterminado"),
        SharedString::from("Auriculares Sony WH-1000XM5 (Estéreo)"),
        SharedString::from("Altavoces Realtek High Definition Audio"),
    ])));
    ajustes.set_salida(1);
    ajustes.set_carpeta("C:\\Users\\Ana\\Videos\\SimpleRec\\Tutoriales-2026".into());
    ajustes.set_tema(if oscuro { 2 } else { 1 });
    ajustes.set_mostrar_barra(true);
    ajustes.set_atajos(atajos_base(false));
    ajustes.set_atajo_escuchando(-1);
}

fn conectar_interactivo(v: &VentanaPrincipal) {
    let weak = v.as_weak();
    let acc = v.global::<Acciones>();
    acc.on_cerrar(move || {
        let _ = slint::quit_event_loop();
    });
    let w2 = weak.clone();
    acc.on_cerrar_aviso(move || {
        if let Some(v) = w2.upgrade() {
            v.global::<Estado>().set_aviso("".into());
        }
    });
    let w3 = weak.clone();
    acc.on_grabar(move || {
        if let Some(v) = w3.upgrade() {
            let e = v.global::<Estado>();
            e.set_vista(Vista::Fin);
        }
    });
    let w4 = weak.clone();
    acc.on_nueva(move || {
        if let Some(v) = w4.upgrade() {
            v.global::<Estado>().set_vista(Vista::Inicio);
        }
    });
    let w5 = weak.clone();
    acc.on_descartar(move || {
        if let Some(v) = w5.upgrade() {
            let e = v.global::<Estado>();
            e.set_vista(Vista::Inicio);
            e.set_aviso("Grabación enviada a la papelera.".into());
            e.set_aviso_es_error(false);
        }
    });
    let w6 = weak.clone();
    acc.on_copiar_video(move || {
        if let Some(v) = w6.upgrade() {
            let e = v.global::<Estado>();
            e.set_aviso("Archivo copiado al portapapeles.".into());
            e.set_aviso_es_error(false);
        }
    });
    let w7 = weak.clone();
    acc.on_renombrar(move |nuevo| {
        if let Some(v) = w7.upgrade() {
            let e = v.global::<Estado>();
            let mut res = e.get_resultado();
            res.nombre = nuevo;
            e.set_resultado(res);
        }
    });

    let aj = v.global::<Ajustes>();
    let w8 = weak.clone();
    aj.on_cambiado(move || {
        if let Some(v) = w8.upgrade() {
            let a = v.global::<Ajustes>();
            let e = v.global::<Estado>();
            if a.get_tema() == 1 {
                e.set_tema_oscuro(false);
            } else if a.get_tema() == 2 {
                e.set_tema_oscuro(true);
            }
            let res_txt = match a.get_resolucion() {
                0 => "Original",
                1 => "1440p",
                2 => "1080p",
                _ => "720p",
            };
            let cal_txt = match a.get_calidad() {
                0 => "Media",
                1 => "Alta",
                _ => "Máxima",
            };
            let cod_txt = if a.get_codec() == 1 { "HEVC" } else { "H.264" };
            e.set_resumen_video(format!("{res_txt} · {} fps · {cal_txt} · {cod_txt}", a.get_fps()).into());
        }
    });
    let w9 = weak.clone();
    aj.on_escuchar_atajo(move |i| {
        if let Some(v) = w9.upgrade() {
            v.global::<Ajustes>().set_atajo_escuchando(i);
        }
    });
    let w10 = weak.clone();
    aj.on_tecla_atajo(move |texto, ctrl, alt, shift, _win| {
        if let Some(v) = w10.upgrade() {
            let a = v.global::<Ajustes>();
            let idx = a.get_atajo_escuchando();
            if idx >= 0 {
                let mut partes = Vec::new();
                if ctrl { partes.push("Ctrl".to_string()); }
                if alt { partes.push("Alt".to_string()); }
                if shift { partes.push("Mayús".to_string()); }
                let t = texto.trim().to_uppercase();
                if !t.is_empty() {
                    partes.push(t);
                    let comb = partes.join(" + ");
                    let mut lista: Vec<Atajo> = (0..a.get_atajos().row_count())
                        .filter_map(|r| a.get_atajos().row_data(r))
                        .collect();
                    if let Some(item) = lista.get_mut(idx as usize) {
                        item.teclas = comb.into();
                        item.error = "".into();
                    }
                    a.set_atajos(ModelRc::new(VecModel::from(lista)));
                    a.set_atajo_escuchando(-1);
                }
            }
        }
    });
    let w11 = weak.clone();
    aj.on_borrar_atajo(move |idx| {
        if let Some(v) = w11.upgrade() {
            let a = v.global::<Ajustes>();
            let mut lista: Vec<Atajo> = (0..a.get_atajos().row_count())
                .filter_map(|r| a.get_atajos().row_data(r))
                .collect();
            if let Some(item) = lista.get_mut(idx as usize) {
                item.teclas = "".into();
                item.error = "".into();
            }
            a.set_atajos(ModelRc::new(VecModel::from(lista)));
        }
    });
    let w12 = weak.clone();
    aj.on_restaurar_atajos(move || {
        if let Some(v) = w12.upgrade() {
            v.global::<Ajustes>().set_atajos(atajos_base(false));
        }
    });
}

enum PasoCaptura {
    Principal {
        nombre: String,
        oscuro: bool,
        config: Box<dyn Fn(&VentanaPrincipal)>,
    },
    BarraPaso {
        nombre: String,
        oscuro: bool,
        fase: Fase,
        silenciado: bool,
    },
    AreaPaso {
        nombre: String,
        hay: bool,
    },
}

fn construir_pasos() -> Vec<PasoCaptura> {
    let mut pasos = Vec::new();
    for (suf, oscuro) in [("oscuro", true), ("claro", false)] {
        pasos.push(PasoCaptura::Principal {
            nombre: format!("01-inicio-pantalla-{suf}.png"),
            oscuro,
            config: Box::new(|_| {}),
        });
        pasos.push(PasoCaptura::Principal {
            nombre: format!("02-inicio-multipantalla-{suf}.png"),
            oscuro,
            config: Box::new(|v| {
                let f = v.global::<Fuentes>();
                f.set_pantallas(pantallas_base(true));
                f.set_pantalla(1);
            }),
        });
        pasos.push(PasoCaptura::Principal {
            nombre: format!("03-inicio-ventanas-25-{suf}.png"),
            oscuro,
            config: Box::new(|v| {
                let f = v.global::<Fuentes>();
                f.set_tipo(TipoFuente::Ventana);
                f.set_ventanas(ventanas_base(25));
                f.set_ventana(0);
            }),
        });
        pasos.push(PasoCaptura::Principal {
            nombre: format!("04-inicio-area-vacia-{suf}.png"),
            oscuro,
            config: Box::new(|v| {
                let f = v.global::<Fuentes>();
                f.set_tipo(TipoFuente::Area);
                f.set_area("".into());
            }),
        });
        pasos.push(PasoCaptura::Principal {
            nombre: format!("05-inicio-area-elegida-{suf}.png"),
            oscuro,
            config: Box::new(|v| {
                let f = v.global::<Fuentes>();
                f.set_tipo(TipoFuente::Area);
                f.set_area("1280 × 720".into());
            }),
        });
        pasos.push(PasoCaptura::Principal {
            nombre: format!("06-inicio-errores-{suf}.png"),
            oscuro,
            config: Box::new(|v| {
                let e = v.global::<Estado>();
                e.set_error_mic("No se pudo abrir el micrófono. Comprueba los permisos de Windows.".into());
                e.set_aviso("El archivo anterior no se pudo copiar al portapapeles.".into());
                e.set_aviso_es_error(true);
            }),
        });
        pasos.push(PasoCaptura::Principal {
            nombre: format!("07-inicio-cargando-{suf}.png"),
            oscuro,
            config: Box::new(|v| {
                v.global::<Fuentes>().set_cargando(true);
            }),
        });
        pasos.push(PasoCaptura::Principal {
            nombre: format!("08-inicio-preparando-{suf}.png"),
            oscuro,
            config: Box::new(|v| {
                v.global::<Estado>().set_fase(Fase::Preparando);
            }),
        });
        pasos.push(PasoCaptura::Principal {
            nombre: format!("09-ajustes-video-{suf}.png"),
            oscuro,
            config: Box::new(|v| {
                v.global::<Estado>().set_vista(Vista::Ajustes);
                v.global::<Ajustes>().set_seccion(SeccionAjustes::Video);
            }),
        });
        pasos.push(PasoCaptura::Principal {
            nombre: format!("10-ajustes-audio-{suf}.png"),
            oscuro,
            config: Box::new(|v| {
                v.global::<Estado>().set_vista(Vista::Ajustes);
                v.global::<Ajustes>().set_seccion(SeccionAjustes::Audio);
            }),
        });
        pasos.push(PasoCaptura::Principal {
            nombre: format!("11-ajustes-atajos-{suf}.png"),
            oscuro,
            config: Box::new(|v| {
                v.global::<Estado>().set_vista(Vista::Ajustes);
                let a = v.global::<Ajustes>();
                a.set_seccion(SeccionAjustes::Atajos);
                a.set_atajos(atajos_base(true));
                a.set_atajo_escuchando(0);
            }),
        });
        pasos.push(PasoCaptura::Principal {
            nombre: format!("12-ajustes-general-{suf}.png"),
            oscuro,
            config: Box::new(|v| {
                v.global::<Estado>().set_vista(Vista::Ajustes);
                v.global::<Ajustes>().set_seccion(SeccionAjustes::General);
            }),
        });
        pasos.push(PasoCaptura::Principal {
            nombre: format!("13-fin-{suf}.png"),
            oscuro,
            config: Box::new(|v| {
                let e = v.global::<Estado>();
                e.set_vista(Vista::Fin);
                let mut res = e.get_resultado();
                res.aviso = "El micrófono se silenció durante 12 segundos.".into();
                e.set_resultado(res);
            }),
        });
        pasos.push(PasoCaptura::BarraPaso {
            nombre: format!("14-barra-cuenta-{suf}.png"),
            oscuro,
            fase: Fase::CuentaAtras,
            silenciado: false,
        });
        pasos.push(PasoCaptura::BarraPaso {
            nombre: format!("14b-barra-preparando-{suf}.png"),
            oscuro,
            fase: Fase::Preparando,
            silenciado: false,
        });
        pasos.push(PasoCaptura::BarraPaso {
            nombre: format!("15-barra-grabando-{suf}.png"),
            oscuro,
            fase: Fase::Grabando,
            silenciado: false,
        });
        pasos.push(PasoCaptura::BarraPaso {
            nombre: format!("16-barra-pausada-{suf}.png"),
            oscuro,
            fase: Fase::Pausada,
            silenciado: true,
        });
        pasos.push(PasoCaptura::BarraPaso {
            nombre: format!("17-barra-guardando-{suf}.png"),
            oscuro,
            fase: Fase::Guardando,
            silenciado: false,
        });
    }

    pasos.push(PasoCaptura::AreaPaso {
        nombre: "18-selector-area-vacio.png".into(),
        hay: false,
    });
    pasos.push(PasoCaptura::AreaPaso {
        nombre: "19-selector-area-activo.png".into(),
        hay: true,
    });

    pasos
}

fn ejecutar_captura(carpeta: PathBuf) {
    fs::create_dir_all(&carpeta).expect("crear carpeta de capturas");

    // Fuera de la pantalla y sin quitar el foco: capturar no molesta a quien usa el equipo.
    let lejos = winit::dpi::PhysicalPosition::new(-8000, -8000);
    slint::BackendSelector::new()
        .backend_name("winit".into())
        .renderer_name("femtovg".into())
        .with_winit_window_attributes_hook(move |a| a.with_active(false).with_skip_taskbar(true).with_position(lejos))
        .select()
        .expect("elegir backend");

    let principal = VentanaPrincipal::new().expect("crear VentanaPrincipal");
    let barra = Barra::new().expect("crear Barra");
    let selector = SelectorArea::new().expect("crear SelectorArea");

    selector
        .window()
        .set_size(slint::LogicalSize::new(960.0, 540.0));
    for ventana in [principal.window(), barra.window(), selector.window()] {
        ventana.set_position(slint::PhysicalPosition::new(-8000, -8000));
    }

    let pasos = Rc::new(construir_pasos());
    let idx = Rc::new(RefCell::new(0usize));
    let esperando_snapshot = Rc::new(RefCell::new(false));
    let timer = slint::Timer::default();

    let p_weak = principal.as_weak();
    let b_weak = barra.as_weak();
    let s_weak = selector.as_weak();
    let pasos_c = pasos.clone();
    let idx_c = idx.clone();
    let esp_c = esperando_snapshot.clone();
    let carpeta_c = carpeta.clone();

    principal.show().expect("mostrar VentanaPrincipal");

    timer.start(
        slint::TimerMode::Repeated,
        Duration::from_millis(280),
        move || {
            let i = *idx_c.borrow();
            if i >= pasos_c.len() {
                if let Some(p) = p_weak.upgrade() { let _ = p.hide(); }
                if let Some(b) = b_weak.upgrade() { let _ = b.hide(); }
                if let Some(s) = s_weak.upgrade() { let _ = s.hide(); }
                let _ = slint::quit_event_loop();
                return;
            }

            let mut esp = esp_c.borrow_mut();
            if !*esp {
                // Fase 1: preparar estado y mostrar la ventana correspondiente
                match &pasos_c[i] {
                    PasoCaptura::Principal { oscuro, config, .. } => {
                        if let Some(b) = b_weak.upgrade() { let _ = b.hide(); }
                        if let Some(s) = s_weak.upgrade() { let _ = s.hide(); }
                        if let Some(p) = p_weak.upgrade() {
                            poblar_base(&p, *oscuro);
                            config(&p);
                            let _ = p.show();
                            p.window().request_redraw();
                        }
                    }
                    PasoCaptura::BarraPaso {
                        oscuro,
                        fase,
                        silenciado,
                        ..
                    } => {
                        if let Some(p) = p_weak.upgrade() { let _ = p.hide(); }
                        if let Some(s) = s_weak.upgrade() { let _ = s.hide(); }
                        if let Some(b) = b_weak.upgrade() {
                            let e = b.global::<Estado>();
                            e.set_tema_oscuro(*oscuro);
                            e.set_fase(*fase);
                            e.set_cuenta(3);
                            e.set_tiempo("01:24".into());
                            e.set_nivel_mic(0.68);
                            e.set_mic_silenciado(*silenciado);
                            let _ = b.show();
                            b.window().request_redraw();
                        }
                    }
                    PasoCaptura::AreaPaso { hay, .. } => {
                        if let Some(p) = p_weak.upgrade() { let _ = p.hide(); }
                        if let Some(b) = b_weak.upgrade() { let _ = b.hide(); }
                        if let Some(s) = s_weak.upgrade() {
                            let a = s.global::<Area>();
                            a.set_escala(1.5);
                            a.set_hay(*hay);
                            a.set_px(180.0);
                            a.set_py(96.0);
                            a.set_ancho(560.0);
                            a.set_alto(315.0);
                            let _ = s.show();
                            s.window().request_redraw();
                        }
                    }
                }
                *esp = true;
            } else {
                // Fase 2: capturar snapshot y avanzar
                let res = match &pasos_c[i] {
                    PasoCaptura::Principal { nombre, .. } => p_weak
                        .upgrade()
                        .ok_or_else(|| "ventana principal cerrada".to_string())
                        .and_then(|p| {
                            let snap = p
                                .window()
                                .take_snapshot()
                                .map_err(|e| format!("snapshot {nombre}: {e}"))?;
                            guardar_png(&carpeta_c.join(nombre), &snap)
                        }),
                    PasoCaptura::BarraPaso { nombre, .. } => b_weak
                        .upgrade()
                        .ok_or_else(|| "barra cerrada".to_string())
                        .and_then(|b| {
                            let snap = b
                                .window()
                                .take_snapshot()
                                .map_err(|e| format!("snapshot {nombre}: {e}"))?;
                            guardar_png(&carpeta_c.join(nombre), &snap)
                        }),
                    PasoCaptura::AreaPaso { nombre, .. } => s_weak
                        .upgrade()
                        .ok_or_else(|| "selector cerrado".to_string())
                        .and_then(|s| {
                            let snap = s
                                .window()
                                .take_snapshot()
                                .map_err(|e| format!("snapshot {nombre}: {e}"))?;
                            guardar_png(&carpeta_c.join(nombre), &snap)
                        }),
                };

                if let Err(err) = res {
                    eprintln!("Error en captura: {err}");
                }
                *esp = false;
                *idx_c.borrow_mut() = i + 1;
            }
        },
    );

    slint::run_event_loop_until_quit().expect("bucle de eventos");
    println!(
        "Capturas guardadas ({}) en {}",
        pasos.len(),
        carpeta.display()
    );
}

fn ejecutar_bench(solo_barra: bool) {
    let fase = Rc::new(RefCell::new(0u32));
    let timer = slint::Timer::default();

    if solo_barra {
        let b = Barra::new().expect("crear Barra");
        let e = b.global::<Estado>();
        e.set_tema_oscuro(true);
        e.set_fase(Fase::Grabando);
        e.set_tiempo("01:24".into());
        b.show().expect("mostrar Barra");
        let bw = b.as_weak();
        let f = fase.clone();
        timer.start(slint::TimerMode::Repeated, Duration::from_millis(33), move || {
            let mut n = f.borrow_mut();
            *n += 1;
            if *n > 150 {
                let _ = slint::quit_event_loop();
                return;
            }
            if let Some(b) = bw.upgrade() {
                let v = ((*n % 30) as f32 / 30.0) * 0.8 + 0.1;
                b.global::<Estado>().set_nivel_mic(v);
            }
        });
        slint::run_event_loop_until_quit().expect("bench barra");
    } else {
        let v = VentanaPrincipal::new().expect("crear VentanaPrincipal");
        poblar_base(&v, true);
        v.show().expect("mostrar VentanaPrincipal");
        let vw = v.as_weak();
        let f = fase.clone();
        timer.start(slint::TimerMode::Repeated, Duration::from_millis(33), move || {
            let mut n = f.borrow_mut();
            *n += 1;
            if *n > 150 {
                let _ = slint::quit_event_loop();
                return;
            }
            if let Some(v) = vw.upgrade() {
                let val = ((*n % 30) as f32 / 30.0) * 0.8 + 0.1;
                v.global::<Estado>().set_nivel_mic(val);
            }
        });
        slint::run_event_loop_until_quit().expect("bench principal");
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut captura: Option<PathBuf> = None;
    let mut vista = String::from("inicio");
    let mut oscuro = true;
    let mut bench = false;
    let mut bench_barra = false;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--captura" if i + 1 < args.len() => {
                captura = Some(PathBuf::from(&args[i + 1]));
                i += 2;
            }
            "--vista" if i + 1 < args.len() => {
                vista = args[i + 1].clone();
                i += 2;
            }
            "--claro" => {
                oscuro = false;
                i += 1;
            }
            "--bench" => {
                bench = true;
                i += 1;
            }
            "--bench-barra" => {
                bench = true;
                bench_barra = true;
                i += 1;
            }
            _ => i += 1,
        }
    }

    if bench {
        ejecutar_bench(bench_barra);
        return;
    }

    if let Some(carpeta) = captura {
        ejecutar_captura(carpeta);
        return;
    }

    match vista.as_str() {
        "barra" | "barra-pausa" | "barra-cuenta" | "barra-guardando" => {
            let b = Barra::new().expect("crear Barra");
            let e = b.global::<Estado>();
            e.set_tema_oscuro(oscuro);
            e.set_tiempo("02:45".into());
            e.set_cuenta(3);
            e.set_nivel_mic(0.65);
            e.set_fase(match vista.as_str() {
                "barra-pausa" => Fase::Pausada,
                "barra-cuenta" => Fase::CuentaAtras,
                "barra-guardando" => Fase::Guardando,
                _ => Fase::Grabando,
            });
            let bw = b.as_weak();
            b.global::<Acciones>().on_pausar(move || {
                if let Some(b) = bw.upgrade() {
                    let e = b.global::<Estado>();
                    e.set_fase(if e.get_fase() == Fase::Pausada {
                        Fase::Grabando
                    } else {
                        Fase::Pausada
                    });
                }
            });
            let bw2 = b.as_weak();
            b.global::<Acciones>().on_silenciar(move || {
                if let Some(b) = bw2.upgrade() {
                    let e = b.global::<Estado>();
                    e.set_mic_silenciado(!e.get_mic_silenciado());
                }
            });
            b.global::<Acciones>().on_finalizar(|| {
                let _ = slint::quit_event_loop();
            });
            b.run().expect("ejecutar Barra");
        }
        "selector" | "selector-area" => {
            let s = SelectorArea::new().expect("crear SelectorArea");
            s.window().set_size(slint::LogicalSize::new(1024.0, 600.0));
            let a = s.global::<Area>();
            a.set_escala(1.25);
            a.set_hay(true);
            a.set_px(200.0);
            a.set_py(120.0);
            a.set_ancho(600.0);
            a.set_alto(338.0);
            a.on_aceptar(|| { let _ = slint::quit_event_loop(); });
            a.on_cancelar(|| { let _ = slint::quit_event_loop(); });
            s.run().expect("ejecutar SelectorArea");
        }
        _ => {
            let v = VentanaPrincipal::new().expect("crear VentanaPrincipal");
            poblar_base(&v, oscuro);
            conectar_interactivo(&v);
            match vista.as_str() {
                "ventanas" => {
                    let f = v.global::<Fuentes>();
                    f.set_tipo(TipoFuente::Ventana);
                    f.set_ventanas(ventanas_base(25));
                    f.set_ventana(0);
                }
                "area" => {
                    v.global::<Fuentes>().set_tipo(TipoFuente::Area);
                }
                "ajustes" => {
                    v.global::<Estado>().set_vista(Vista::Ajustes);
                }
                "fin" => {
                    v.global::<Estado>().set_vista(Vista::Fin);
                }
                _ => {}
            }
            v.run().expect("ejecutar VentanaPrincipal");
        }
    }
}
