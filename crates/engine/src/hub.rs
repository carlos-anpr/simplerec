use crate::audio::{Input, InputKind, Mixer, list_devices};
use crate::win::capture::Shared;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU32, Ordering},
};

pub use crate::audio::Device as AudioDevice;
pub fn list_microphones() -> Vec<AudioDevice> {
    list_devices(InputKind::Microphone)
}
pub fn list_outputs() -> Vec<AudioDevice> {
    list_devices(InputKind::System)
}

#[derive(Clone, Debug)]
pub struct AudioConfig {
    pub enabled: bool,
    pub device: Option<String>,
    pub gain: f32,
    pub denoise: bool,
}
#[derive(Debug, Default, Clone, Copy)]
pub struct Levels {
    pub mic: f32,
    pub system: f32,
}
#[derive(Debug, Default, Clone)]
pub struct AudioErrors {
    pub mic: Option<String>,
    pub system: Option<String>,
}

#[derive(Default)]
struct Channel {
    input: Option<Arc<Input>>,
    wanted: Option<String>,
    gain: f32,
    muted: bool,
    level: f32,
}
impl Channel {
    fn error(&self) -> Option<String> {
        self.input.as_ref()?.shared.error()
    }
    fn peak(&mut self) -> f32 {
        let Some(input) = &self.input else { return 0. };
        let (l, r) = input.shared.stereo_peaks();
        self.level = (self.level * 0.87).max(l.max(r) * input.shared.gain()).min(1.);
        self.level
    }
}

fn resolve_device(requested: Option<&str>, available: &[AudioDevice]) -> Option<String> {
    let id = requested?;
    available.iter().any(|d| d.id == id).then(|| id.to_owned())
}

fn configure_channel(
    channel: &Mutex<Channel>,
    config_lock: &Mutex<()>,
    c: AudioConfig,
    available: &[AudioDevice],
    start: impl FnOnce(Option<String>, f32) -> Arc<Input>,
) {
    let _serial = config_lock.lock().unwrap();
    let effective = resolve_device(c.device.as_deref(), available);
    let (old, gain) = {
        let mut ch = channel.lock().unwrap();
        ch.wanted = c.device;
        if !c.enabled {
            ch.level = 0.;
            let old = ch.input.take();
            drop(ch);
            drop(old);
            return;
        }
        ch.gain = c.gain;
        let gain = if ch.muted { 0. } else { ch.gain };
        if ch.input.as_ref().is_some_and(|i| i.device == effective) {
            let shared = &ch.input.as_ref().unwrap().shared;
            shared.set_gain(gain);
            shared.set_denoise(c.denoise);
            return;
        }
        // Sacar y soltar la entrada anterior fuera del bloqueo antes de abrir la nueva.
        (ch.input.take(), gain)
    };
    drop(old);

    let new_input = start(effective, gain);
    new_input.shared.set_denoise(c.denoise);

    let mut ch = channel.lock().unwrap();
    let gain = if ch.muted { 0. } else { ch.gain };
    new_input.shared.set_gain(gain);
    ch.input = Some(new_input);
}

#[derive(Default)]
pub struct AudioHub {
    mic: Mutex<Channel>,
    system: Mutex<Channel>,
    mic_cfg: Mutex<()>,
    system_cfg: Mutex<()>,
    last_mic: AtomicU32,
    last_system: AtomicU32,
    last_err_mic: Mutex<Option<String>>,
    last_err_system: Mutex<Option<String>>,
}
impl AudioHub {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn set_mic(&self, c: AudioConfig) {
        let available = if c.enabled && c.device.is_some() {
            list_devices(InputKind::Microphone)
        } else {
            Vec::new()
        };
        configure_channel(&self.mic, &self.mic_cfg, c, &available, |dev, gain| {
            Arc::new(Input::start(InputKind::Microphone, dev, gain, None))
        });
    }
    pub fn set_system(&self, c: AudioConfig) {
        let available = if c.enabled && c.device.is_some() {
            list_devices(InputKind::System)
        } else {
            Vec::new()
        };
        configure_channel(&self.system, &self.system_cfg, c, &available, |dev, gain| {
            Arc::new(Input::start(InputKind::System, dev, gain, None))
        });
    }
    pub fn mute_mic(&self, muted: bool) {
        let mut mic = self.mic.lock().unwrap();
        mic.muted = muted;
        if let Some(i) = &mic.input {
            i.shared.set_gain(if muted { 0. } else { mic.gain });
        }
    }
    pub fn levels(&self) -> Levels {
        fn level(channel: &Mutex<Channel>, last: &AtomicU32) -> f32 {
            if let Ok(mut c) = channel.try_lock() {
                last.store(c.peak().to_bits(), Ordering::Relaxed);
            }
            f32::from_bits(last.load(Ordering::Relaxed))
        }
        Levels {
            mic: level(&self.mic, &self.last_mic),
            system: level(&self.system, &self.last_system),
        }
    }
    pub fn errors(&self) -> AudioErrors {
        fn error(channel: &Mutex<Channel>, last: &Mutex<Option<String>>) -> Option<String> {
            if let Ok(c) = channel.try_lock() {
                let current = c.error();
                *last.lock().unwrap() = current.clone();
                return current;
            }
            last.lock().unwrap().clone()
        }
        AudioErrors {
            mic: error(&self.mic, &self.last_err_mic),
            system: error(&self.system, &self.last_err_system),
        }
    }
    pub(crate) fn inputs(&self) -> Vec<Arc<Input>> {
        [self.mic.lock().unwrap().input.clone(), self.system.lock().unwrap().input.clone()]
            .into_iter()
            .flatten()
            .collect()
    }
}
pub(crate) struct Mix {
    _mixer: Mixer,
    _inputs: Vec<Arc<Input>>,
}
impl Mix {
    pub fn start(inputs: Vec<Arc<Input>>, separate: bool, shared: Arc<Shared>) -> Self {
        let mixer = Mixer::start(
            inputs.iter().map(|i| i.shared.clone()).collect(),
            separate,
            shared.encoder_ready.clone(),
            shared.clock.clone(),
            move |track, data| {
                if let Some(e) = shared.encoder.lock().unwrap().as_ref() {
                    e.push_audio(track, data)
                }
            },
        );
        Self {
            _mixer: mixer,
            _inputs: inputs,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn los_medidores_conservan_el_ultimo_valor_durante_un_cambio() {
        fn send_sync<T: Send + Sync>() {}
        fn send<T: Send>() {}
        send_sync::<AudioHub>();
        send::<crate::Recorder>();
        let hub = AudioHub::new();
        hub.last_mic.store(0.75f32.to_bits(), Ordering::Relaxed);
        *hub.last_err_mic.lock().unwrap() = Some("Micrófono desconectado".into());
        let _changing = hub.mic.lock().unwrap();
        assert_eq!(hub.levels().mic, 0.75);
        assert_eq!(hub.errors().mic.as_deref(), Some("Micrófono desconectado"));
    }

    #[test]
    fn reemplazo_cierra_la_entrada_anterior_antes_de_abrir_la_nueva() {
        let channel = Mutex::new(Channel::default());
        let cfg_lock = Mutex::new(());
        let first_closed = Arc::new(AtomicBool::new(false));
        let first_closed_c = first_closed.clone();
        let devices = vec![AudioDevice {
            id: "mic-usb".into(),
            name: "Mic USB".into(),
        }];

        configure_channel(
            &channel,
            &cfg_lock,
            AudioConfig {
                enabled: true,
                device: None,
                gain: 1.0,
                denoise: false,
            },
            &devices,
            move |dev, gain| {
                Arc::new(Input::start_with_for_test(InputKind::Microphone, dev, gain, move |shared| {
                    while !shared.stopped() {
                        std::thread::sleep(std::time::Duration::from_millis(2));
                    }
                    first_closed_c.store(true, Ordering::Release);
                    Ok(())
                }))
            },
        );

        let opened_after_close = Arc::new(AtomicBool::new(false));
        let opened_after_close_c = opened_after_close.clone();
        let first_closed_check = first_closed.clone();
        configure_channel(
            &channel,
            &cfg_lock,
            AudioConfig {
                enabled: true,
                device: Some("mic-usb".into()),
                gain: 1.0,
                denoise: true,
            },
            &devices,
            move |dev, gain| {
                assert!(
                    first_closed_check.load(Ordering::Acquire),
                    "la entrada anterior seguia abierta al abrir la nueva"
                );
                opened_after_close_c.store(true, Ordering::Release);
                Arc::new(Input::start_with_for_test(InputKind::Microphone, dev, gain, |shared| {
                    while !shared.stopped() {
                        std::thread::sleep(std::time::Duration::from_millis(2));
                    }
                    Ok(())
                }))
            },
        );

        assert!(opened_after_close.load(Ordering::Acquire));
    }

    #[test]
    fn dispositivo_ausente_cae_al_predeterminado_y_vuelve_al_reaparecer() {
        let channel = Mutex::new(Channel::default());
        let cfg_lock = Mutex::new(());
        let cfg = AudioConfig {
            enabled: true,
            device: Some("mic-usb".into()),
            gain: 1.0,
            denoise: false,
        };
        let idle = |dev, gain| {
            Arc::new(Input::start_with_for_test(InputKind::Microphone, dev, gain, |shared| {
                while !shared.stopped() {
                    std::thread::sleep(std::time::Duration::from_millis(2));
                }
                Ok(())
            }))
        };

        // Desconectado: cae al predeterminado (None) pero recuerda el pedido.
        configure_channel(&channel, &cfg_lock, cfg.clone(), &[], idle);
        {
            let ch = channel.lock().unwrap();
            assert_eq!(ch.wanted.as_deref(), Some("mic-usb"));
            assert_eq!(ch.input.as_ref().unwrap().device, None);
        }

        // Reaparece: vuelve al dispositivo elegido.
        let present = vec![AudioDevice {
            id: "mic-usb".into(),
            name: "Mic USB".into(),
        }];
        configure_channel(&channel, &cfg_lock, cfg.clone(), &present, idle);
        {
            let ch = channel.lock().unwrap();
            assert_eq!(ch.input.as_ref().unwrap().device.as_deref(), Some("mic-usb"));
        }

        // Vuelve a desconectarse: vuelve a caer al predeterminado.
        configure_channel(&channel, &cfg_lock, cfg, &[], idle);
        {
            let ch = channel.lock().unwrap();
            assert_eq!(ch.input.as_ref().unwrap().device, None);
        }
    }
}
