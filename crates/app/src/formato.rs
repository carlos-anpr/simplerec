use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// "MM:SS" o "H:MM:SS" a partir de la duración, sin decimales.
pub fn tiempo(duracion: Duration) -> String {
    let total = duracion.as_secs();
    let horas = total / 3600;
    let minutos = (total % 3600) / 60;
    let segundos = total % 60;
    if horas == 0 {
        format!("{minutos:02}:{segundos:02}")
    } else {
        format!("{horas}:{minutos:02}:{segundos:02}")
    }
}

/// Tamaño en base 1024 con una coma decimal: "0 B", "1,0 KB", "48,3 MB".
pub fn tamano(bytes: u64) -> String {
    const UNIDADES: [&str; 7] = ["B", "KB", "MB", "GB", "TB", "PB", "EB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut valor = bytes as f64;
    let mut unidad = 0;
    // Se adelanta la unidad si el redondeo a un decimal daría "1024,0 KB".
    while valor >= 1023.95 && unidad + 1 < UNIDADES.len() {
        valor /= 1024.0;
        unidad += 1;
    }
    let texto = format!("{valor:.1}").replace('.', ",");
    format!("{texto} {}", UNIDADES[unidad])
}

/// Estima cuánto cabe en el espacio libre con el ritmo de bits indicado.
pub fn espacio(libres: u64, bits_por_segundo: u64) -> String {
    if bits_por_segundo == 0 {
        return String::new();
    }
    let segundos = libres as f64 * 8.0 / bits_por_segundo as f64;
    if segundos < 300.0 {
        if segundos < 60.0 {
            return "Queda poco espacio: menos de 1 min".to_string();
        }
        let minutos = (segundos / 60.0).round() as u64;
        return format!("Queda poco espacio: unos {minutos} min");
    }
    let minutos = (segundos / 60.0).round() as u64;
    if minutos < 60 {
        return format!("Caben unos {minutos} min");
    }
    let horas = (segundos / 3600.0).round().max(1.0) as u64;
    format!("Caben unas {horas} h")
}

/// Propone un MP4 nuevo para esa fecha (año, mes, día, hora, minuto, segundo) sin pisar ninguno.
pub fn nombre_nuevo(dir: &Path, fecha: [u32; 6]) -> PathBuf {
    let base = format!(
        "Grabación {:04}-{:02}-{:02} {:02}.{:02}.{:02}",
        fecha[0], fecha[1], fecha[2], fecha[3], fecha[4], fecha[5]
    );
    let primero = dir.join(format!("{base}.mp4"));
    if !primero.exists() {
        return primero;
    }
    let mut numero: u64 = 2;
    loop {
        let candidato = dir.join(format!("{base} ({numero}).mp4"));
        if !candidato.exists() {
            return candidato;
        }
        numero += 1;
    }
}

/// Comprueba que el nombre sea válido como nombre de archivo en Windows y lo devuelve tal cual.
pub fn limpiar_nombre(nombre: &str) -> Result<String, String> {
    if nombre.trim().is_empty() {
        return Err("El nombre no puede estar vacío.".to_string());
    }
    if nombre.chars().any(|c| {
        c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
    }) {
        return Err(
            "El nombre no puede contener < > : \" / \\ | ? * ni caracteres de control.".to_string(),
        );
    }
    if nombre.ends_with('.') || nombre.ends_with(' ') {
        return Err("El nombre no puede terminar en punto ni en espacio.".to_string());
    }
    if nombre.encode_utf16().count() > 255 {
        return Err("El nombre es demasiado largo (máximo 255 caracteres).".to_string());
    }
    let base = nombre.split('.').next().unwrap_or("").trim_end_matches(' ');
    if es_nombre_reservado(base) {
        return Err(format!(
            "«{nombre}» es un nombre reservado por Windows; elige otro."
        ));
    }
    Ok(nombre.to_string())
}

fn es_nombre_reservado(base: &str) -> bool {
    let mayusculas = base.to_uppercase();
    if matches!(mayusculas.as_str(), "CON" | "PRN" | "AUX" | "NUL") {
        return true;
    }
    for prefijo in ["COM", "LPT"] {
        if let Some(resto) = mayusculas.strip_prefix(prefijo)
            && matches!(
                resto,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        {
            return true;
        }
    }
    false
}

/// Renombra el archivo conservando su extensión, sin pisar otro archivo existente.
pub fn renombrar(ruta: &Path, nuevo: &str) -> Result<PathBuf, String> {
    if !ruta.is_file() {
        return Err("El archivo que quieres renombrar ya no existe.".to_string());
    }
    let extension = ruta.extension();
    let base = quitar_extension_si_coincide(nuevo, extension);
    let limpio = limpiar_nombre(base)?;

    let mut nombre_os = OsString::from(&limpio);
    if let Some(ext) = extension {
        nombre_os.push(".");
        nombre_os.push(ext);
    }
    if nombre_os.to_string_lossy().encode_utf16().count() > 255 {
        return Err("El nombre es demasiado largo (máximo 255 caracteres).".to_string());
    }

    let dir = ruta.parent().unwrap_or_else(|| Path::new(""));
    let destino = dir.join(&nombre_os);
    if destino == ruta {
        return Ok(destino);
    }

    let mut solo_cambia_mayusculas = false;
    if destino.exists() {
        // En Windows el destino puede "existir" por ser el mismo archivo con otras mayúsculas.
        let es_el_mismo = match (ruta.canonicalize(), destino.canonicalize()) {
            (Ok(actual), Ok(nuevo)) => actual == nuevo,
            _ => false,
        };
        if !es_el_mismo {
            return Err(format!(
                "Ya existe un archivo llamado «{}».",
                nombre_os.to_string_lossy()
            ));
        }
        solo_cambia_mayusculas = true;
    }

    match fs::rename(ruta, &destino) {
        Ok(()) => Ok(destino),
        Err(e) => {
            // NTFS a veces necesita pasar por un nombre temporal para cambiar solo mayúsculas.
            if solo_cambia_mayusculas && renombrar_en_dos_pasos(ruta, &destino, dir) {
                return Ok(destino);
            }
            Err(format!("No se pudo renombrar el archivo: {e}"))
        }
    }
}

fn quitar_extension_si_coincide<'a>(
    nuevo: &'a str,
    extension: Option<&std::ffi::OsStr>,
) -> &'a str {
    let Some(extension) = extension else {
        return nuevo;
    };
    let extension = extension.to_string_lossy();
    let sufijo_chars = extension.chars().count() + 1;
    let total_chars = nuevo.chars().count();
    if total_chars < sufijo_chars {
        return nuevo;
    }
    let Some((inicio, _)) = nuevo.char_indices().nth(total_chars - sufijo_chars) else {
        return nuevo;
    };
    let sufijo = &nuevo[inicio..];
    let Some(resto) = sufijo.strip_prefix('.') else {
        return nuevo;
    };
    if resto.to_lowercase() == extension.to_lowercase() {
        &nuevo[..inicio]
    } else {
        nuevo
    }
}

fn renombrar_en_dos_pasos(origen: &Path, destino: &Path, dir: &Path) -> bool {
    static CONTADOR: AtomicU64 = AtomicU64::new(0);
    let temporal = loop {
        let n = CONTADOR.fetch_add(1, Ordering::Relaxed);
        let candidato = dir.join(format!(
            ".simplerec-renombrando-{}-{n}.tmp",
            std::process::id()
        ));
        if !candidato.exists() {
            break candidato;
        }
    };
    if fs::rename(origen, &temporal).is_err() {
        return false;
    }
    match fs::rename(&temporal, destino) {
        Ok(()) => true,
        Err(_) => {
            let _ = fs::rename(&temporal, origen);
            false
        }
    }
}

#[cfg(test)]
mod pruebas {
    use super::*;

    fn dir_temporal(nombre: &str) -> PathBuf {
        static CONTADOR: AtomicU64 = AtomicU64::new(0);
        let ruta = std::env::temp_dir().join(format!(
            "simplerec-formato-{nombre}-{}-{}",
            std::process::id(),
            CONTADOR.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&ruta);
        fs::create_dir_all(&ruta).expect("crear carpeta temporal");
        ruta
    }

    #[test]
    fn tiempo_en_minutos_y_horas() {
        assert_eq!(tiempo(Duration::from_secs(0)), "00:00");
        assert_eq!(tiempo(Duration::from_secs(5)), "00:05");
        assert_eq!(tiempo(Duration::from_secs(65)), "01:05");
        assert_eq!(tiempo(Duration::from_secs(3599)), "59:59");
        assert_eq!(tiempo(Duration::from_secs(3600)), "1:00:00");
        assert_eq!(tiempo(Duration::from_secs(3661)), "1:01:01");
        assert_eq!(tiempo(Duration::from_secs(36000 + 61)), "10:01:01");
        assert_eq!(tiempo(Duration::from_millis(1999)), "00:01");
    }

    #[test]
    fn tamano_con_coma_decimal_y_base_1024() {
        assert_eq!(tamano(0), "0 B");
        assert_eq!(tamano(1023), "1023 B");
        assert_eq!(tamano(1024), "1,0 KB");
        assert_eq!(tamano(1536), "1,5 KB");
        assert_eq!(tamano(1024 * 1024), "1,0 MB");
        assert_eq!(tamano(50_646_220), "48,3 MB");
        // 1048575 bytes son 1023,999 KB: debe redondear a 1,0 MB y no a 1024,0 KB.
        assert_eq!(tamano(1_048_575), "1,0 MB");
        assert_eq!(tamano(1024_u64.pow(3)), "1,0 GB");
        assert_eq!(tamano(1024_u64.pow(4)), "1,0 TB");
    }

    #[test]
    fn espacio_avisa_cuando_queda_poco() {
        let bps = 4_000_000; // 0,5 MB/s
        let bytes_por_hora = bps / 8 * 3600;
        assert_eq!(espacio(14 * bytes_por_hora, bps), "Caben unas 14 h");
        assert_eq!(espacio((bps / 8) * 60 * 35, bps), "Caben unos 35 min");
        assert_eq!(
            espacio((bps / 8) * 60 * 4, bps),
            "Queda poco espacio: unos 4 min"
        );
        assert_eq!(espacio((bps / 8) * 60 * 5, bps), "Caben unos 5 min");
        assert_eq!(
            espacio((bps / 8) * 30, bps),
            "Queda poco espacio: menos de 1 min"
        );
        assert_eq!(espacio(0, bps), "Queda poco espacio: menos de 1 min");
        assert_eq!(espacio(1_000_000_000, 0), "");
        // 3599 s deben mostrarse como 1 h, no como 60 min.
        assert_eq!(espacio((bps / 8) * 3599, bps), "Caben unas 1 h");
    }

    #[test]
    fn nombre_nuevo_con_fecha_y_sin_pisar() {
        let dir = dir_temporal("nombres");
        let fecha = [2026, 12, 30, 17, 45, 10];
        let primero = nombre_nuevo(&dir, fecha);
        assert_eq!(
            primero.file_name().and_then(|n| n.to_str()),
            Some("Grabación 2026-12-30 17.45.10.mp4")
        );
        assert_eq!(primero.parent(), Some(dir.as_path()));
        fs::write(&primero, b"x").expect("crear primero");

        let segundo = nombre_nuevo(&dir, fecha);
        assert_eq!(
            segundo.file_name().and_then(|n| n.to_str()),
            Some("Grabación 2026-12-30 17.45.10 (2).mp4")
        );
        fs::write(&segundo, b"x").expect("crear segundo");

        let tercero = nombre_nuevo(&dir, fecha);
        assert_eq!(
            tercero.file_name().and_then(|n| n.to_str()),
            Some("Grabación 2026-12-30 17.45.10 (3).mp4")
        );

        let otra = nombre_nuevo(&dir, [2026, 1, 2, 3, 4, 5]);
        assert_eq!(
            otra.file_name().and_then(|n| n.to_str()),
            Some("Grabación 2026-01-02 03.04.05.mp4")
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn limpiar_nombre_rechaza_lo_invalido_en_windows() {
        assert_eq!(
            limpiar_nombre("Mi tutorial").expect("válido"),
            "Mi tutorial"
        );
        assert_eq!(limpiar_nombre("Clase 1.v2").expect("válido"), "Clase 1.v2");
        assert!(limpiar_nombre("").is_err());
        assert!(limpiar_nombre("   ").is_err());
        for prohibido in ['<', '>', ':', '"', '/', '\\', '|', '?', '*'] {
            let nombre = format!("a{prohibido}b");
            assert!(
                limpiar_nombre(&nombre).is_err(),
                "debería rechazar {nombre:?}"
            );
        }
        assert!(limpiar_nombre("a\nb").is_err());
        assert!(limpiar_nombre("a\0b").is_err());
        assert!(limpiar_nombre("tutorial.").is_err());
        assert!(limpiar_nombre("tutorial ").is_err());
        assert!(limpiar_nombre(".").is_err());
        assert!(limpiar_nombre("..").is_err());

        for reservado in [
            "CON",
            "con",
            "PRN",
            "AUX",
            "NUL",
            "nul",
            "COM1",
            "com9",
            "LPT1",
            "LPT9",
            "CON.txt",
            "nul.tar.gz",
            "COM¹",
            "lpt³",
        ] {
            assert!(
                limpiar_nombre(reservado).is_err(),
                "debería rechazar {reservado:?}"
            );
        }
        for valido in [
            "CONO", "COM0", "COM10", "LPT10", "AUXILIAR", "NULO", "com1x",
        ] {
            assert!(limpiar_nombre(valido).is_ok(), "debería aceptar {valido:?}");
        }

        let maximo = "a".repeat(255);
        assert!(limpiar_nombre(&maximo).is_ok());
        let demasiado = "a".repeat(256);
        assert!(limpiar_nombre(&demasiado).is_err());
        // 128 emojis ocupan 256 unidades UTF-16, el límite de Windows es 255.
        let emojis = "😀".repeat(128);
        assert!(limpiar_nombre(&emojis).is_err());
    }

    #[test]
    fn renombrar_conserva_extension_y_contenido() {
        let dir = dir_temporal("renombrar");
        let viejo = dir.join("viejo.mp4");
        fs::write(&viejo, b"contenido").expect("crear archivo");

        let nuevo = renombrar(&viejo, "nuevo").expect("renombrar");
        assert_eq!(nuevo, dir.join("nuevo.mp4"));
        assert!(!viejo.exists());
        assert_eq!(fs::read(&nuevo).expect("leer"), b"contenido");

        // Si el nombre nuevo ya trae la extensión original, no se duplica.
        let otro = renombrar(&nuevo, "otro.mp4").expect("renombrar con extensión");
        assert_eq!(otro, dir.join("otro.mp4"));
        assert_eq!(fs::read(&otro).expect("leer"), b"contenido");

        // También vale si la extensión nueva está en mayúsculas.
        let mayus = renombrar(&otro, "Mayus.MP4").expect("renombrar extensión mayúscula");
        assert_eq!(mayus, dir.join("Mayus.mp4"));

        // Un archivo sin extensión se queda sin ella.
        let sin_ext = dir.join("sin");
        fs::write(&sin_ext, b"x").expect("crear sin extensión");
        let renombrado = renombrar(&sin_ext, "archivo.punto").expect("renombrar sin extensión");
        assert_eq!(renombrado, dir.join("archivo.punto"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn renombrar_no_pisa_otro_archivo() {
        let dir = dir_temporal("no-pisa");
        let origen = dir.join("origen.mp4");
        let ocupado = dir.join("ocupado.mp4");
        fs::write(&origen, b"origen").expect("crear origen");
        fs::write(&ocupado, b"ocupado").expect("crear ocupado");

        let error = renombrar(&origen, "ocupado").expect_err("no debe pisar");
        assert!(error.contains("Ya existe"));
        assert_eq!(fs::read(&origen).expect("leer origen"), b"origen");
        assert_eq!(fs::read(&ocupado).expect("leer ocupado"), b"ocupado");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn renombrar_permite_cambiar_solo_mayusculas() {
        let dir = dir_temporal("mayusculas");
        let origen = dir.join("grabacion.mp4");
        fs::write(&origen, b"datos").expect("crear archivo");

        let nuevo = renombrar(&origen, "Grabacion").expect("solo mayúsculas");
        assert_eq!(nuevo, dir.join("Grabacion.mp4"));
        assert_eq!(
            nuevo.file_name().and_then(|n| n.to_str()),
            Some("Grabacion.mp4")
        );
        assert_eq!(fs::read(&nuevo).expect("leer"), b"datos");
        let nombres: Vec<String> = fs::read_dir(&dir)
            .expect("leer dir")
            .map(|e| {
                e.expect("entrada")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        assert_eq!(nombres, vec!["Grabacion.mp4".to_string()]);

        // El mismo nombre exacto no es un error.
        let igual = renombrar(&nuevo, "Grabacion").expect("mismo nombre");
        assert_eq!(igual, nuevo);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn renombrar_rechaza_nombres_invalidos_y_archivo_inexistente() {
        let dir = dir_temporal("rechazos");
        let origen = dir.join("clase.mp4");
        fs::write(&origen, b"x").expect("crear archivo");

        assert!(renombrar(&origen, "").is_err());
        assert!(renombrar(&origen, "CON").is_err());
        assert!(renombrar(&origen, "con.mp4").is_err());
        assert!(renombrar(&origen, "a/b").is_err());
        assert!(renombrar(&origen, "nombre.").is_err());
        assert!(origen.exists());

        let inexistente = dir.join("no-existe.mp4");
        let error = renombrar(&inexistente, "otro").expect_err("no existe");
        assert!(error.contains("no existe"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn renombrar_conserva_extension_si_el_nombre_base_es_largo() {
        let dir = dir_temporal("largo");
        let origen = dir.join("a.mp4");
        fs::write(&origen, b"x").expect("crear");
        let base = "b".repeat(252); // 252 + ".mp4" = 256, se pasa del límite
        assert!(renombrar(&origen, &base).is_err());
        let base_ok = "b".repeat(251); // 251 + ".mp4" = 255
        let nuevo = renombrar(&origen, &base_ok).expect("cabe justo");
        assert_eq!(
            nuevo.file_name().and_then(|n| n.to_str()).map(str::len),
            Some(255)
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
