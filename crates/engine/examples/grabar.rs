use simplerec_engine::*;
use std::{
    path::PathBuf,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

fn main() -> Result<(), String> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let has = |flag: &str| args.iter().any(|a| a == flag);
    let value = |flag: &str| args.windows(2).find(|a| a[0] == flag).map(|a| a[1].as_str());
    let number =
        |flag: &str, default: u32| value(flag).map_or(Ok(default), |v| v.parse().map_err(|_| format!("Valor incorrecto para {flag}")));
    if let Some(dir) = value("--recuperar") {
        println!("{:?}", recovery::recover(std::path::Path::new(dir)));
        return Ok(());
    }
    let sources = list_sources();
    if has("--listar") {
        for s in sources {
            println!("{s:?} {:?}", capabilities(s.id))
        }
        return Ok(());
    }
    let source = if let Some(title) = value("--ventana") {
        sources
            .iter()
            .find(|s| matches!(s.id, SourceId::Window(_)) && s.name.to_lowercase().contains(&title.to_lowercase()))
    } else {
        let n = number("--monitor", 1)?;
        sources
            .iter()
            .filter(|s| matches!(s.id, SourceId::Monitor(_)))
            .nth(n.checked_sub(1).ok_or("Los monitores empiezan en 1")? as usize)
    }
    .ok_or("No se encontró la fuente")?;
    println!("{source:?}");
    let region = value("--region")
        .map(|v| {
            let p = v
                .split(',')
                .map(str::parse::<u32>)
                .collect::<Result<Vec<_>, _>>()
                .map_err(|_| "Región inválida")?;
            let [x, y, width, height] = p.try_into().map_err(|_| "Se necesitan x,y,w,h")?;
            Ok::<_, &str>(Region { x, y, width, height })
        })
        .transpose()?;
    let resolution = match number("--res", 0)? {
        0 => Resolution::Native,
        2160 => Resolution::P2160,
        1440 => Resolution::P1440,
        1080 => Resolution::P1080,
        720 => Resolution::P720,
        _ => return Err("Resolución inválida".into()),
    };
    let codec = match value("--codec").unwrap_or("h264") {
        "hevc" => Codec::Hevc,
        "h264" => Codec::H264,
        _ => return Err("Códec inválido".into()),
    };
    let path = PathBuf::from(value("--out").ok_or("Falta --out")?);
    set_state_dir(
        std::path::absolute(&path)
            .map_err(|e| e.to_string())?
            .parent()
            .ok_or("Ruta inválida")?
            .into(),
    );
    let duration = Duration::from_secs(number("--segundos", 6)?.into());
    let hub = AudioHub::new();
    let config = AudioConfig {
        enabled: true,
        device: None,
        gain: 1.,
        denoise: false,
    };
    if has("--mic") {
        hub.set_mic(config.clone());
    }
    if has("--sistema") {
        hub.set_system(config);
    }
    let request = RecordRequest {
        source: source.id,
        region,
        fps: number("--fps", 30)?,
        resolution,
        quality: Quality::High,
        codec,
        hardware: !has("--software"),
        cursor: true,
        separate_tracks: has("--pistas"),
        path,
    };
    let recorder = Recorder::start(request, &hub, Arc::new(|| {}))?;
    let start = Instant::now();
    let mut paused = false;
    while start.elapsed() < duration && recorder.status().ended.is_none() {
        let now = start.elapsed();
        let pause = (has("--pausa") && now >= duration / 3 && now < duration * 2 / 3)
            || (has("--parar-en-pausa") && now >= duration * 2 / 3);
        if paused != pause {
            recorder.set_paused(pause);
            paused = pause;
        }
        thread::sleep(Duration::from_millis(20));
    }
    println!("{:?} {:?}", hub.errors(), recorder.status());
    println!("{:?}", recorder.stop()?);
    Ok(())
}
