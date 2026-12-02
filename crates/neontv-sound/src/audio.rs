//! Audio output through rodio (cpal → ALSA, which PipeWire and PulseAudio
//! serve through their ALSA plugins). Without a usable device the service
//! runs silently and still reports what it would have played.

use rodio::cpal::traits::HostTrait;
use rodio::{Decoder, DeviceSinkBuilder, DeviceTrait, MixerDeviceSink, Player, Source};
use std::fs::File;
use std::io::BufReader;
use std::path::Path;

pub struct Output {
    sink: Option<MixerDeviceSink>,
    /// Name of the opened device, or why none is open.
    pub status: Result<String, String>,
}

impl std::fmt::Debug for Output {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Output").field("status", &self.status).finish_non_exhaustive()
    }
}

impl Output {
    /// No device: everything is accepted and nothing is heard.
    pub fn silent(reason: impl Into<String>) -> Self {
        Self { sink: None, status: Err(reason.into()) }
    }

    /// Open `device` (`default`, or part of a device name).
    pub fn open(device: &str) -> Self {
        let result = if device.is_empty() || device == "default" {
            DeviceSinkBuilder::open_default_sink().map(|s| (s, "default".to_owned())).map_err(|e| e.to_string())
        } else {
            open_named(device)
        };
        match result {
            Ok((mut sink, name)) => {
                sink.log_on_drop(false);
                tracing::info!("audio output: {name}");
                Self { sink: Some(sink), status: Ok(name) }
            }
            Err(e) => {
                tracing::warn!("no audio output ({e}); sounds are silent");
                Self::silent(e)
            }
        }
    }

    pub fn is_audible(&self) -> bool {
        self.sink.is_some()
    }

    /// Play a file once at `volume` (0–1) and playback `speed` (pitch).
    pub fn play(&self, path: &Path, volume: f32, speed: f32) -> Result<(), String> {
        let decoder = decode(path)?;
        if let Some(sink) = &self.sink {
            sink.mixer().add(decoder.amplify(volume).speed(speed));
        }
        Ok(())
    }

    /// A one-shot player for a file (so it can be stopped), and its length.
    pub fn one_shot(&self, path: &Path, volume: f32) -> Result<(Option<Player>, f64), String> {
        let decoder = decode(path)?;
        let secs = decoder.total_duration().map_or(3.0, |d| d.as_secs_f64());
        let Some(sink) = &self.sink else { return Ok((None, secs)) };
        let player = Player::connect_new(sink.mixer());
        player.set_volume(volume);
        player.append(decoder);
        Ok((Some(player), secs))
    }

    /// A one-shot player for generated mono samples.
    pub fn samples(&self, samples: Vec<f32>, rate: u32, volume: f32) -> Option<Player> {
        let sink = self.sink.as_ref()?;
        let rate = std::num::NonZero::new(rate)?;
        let player = Player::connect_new(sink.mixer());
        player.set_volume(volume);
        player.append(rodio::buffer::SamplesBuffer::new(std::num::NonZero::new(1u16).expect("one"), rate, samples));
        Some(player)
    }

    /// A looping music player for `path`, started silent (fade it in).
    pub fn music(&self, path: &Path) -> Result<Option<Player>, String> {
        let file = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let looped = Decoder::new_looped(BufReader::new(file)).map_err(|e| format!("{}: {e}", path.display()))?;
        let Some(sink) = &self.sink else { return Ok(None) };
        let player = Player::connect_new(sink.mixer());
        player.set_volume(0.0);
        player.append(looped);
        Ok(Some(player))
    }
}

fn decode(path: &Path) -> Result<Decoder<BufReader<File>>, String> {
    let file = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    Decoder::try_from(file).map_err(|e| format!("{}: {e}", path.display()))
}

fn open_named(want: &str) -> Result<(MixerDeviceSink, String), String> {
    let host = rodio::cpal::default_host();
    let devices = host.output_devices().map_err(|e| e.to_string())?;
    let want_lc = want.to_lowercase();
    for d in devices {
        let Ok(desc) = d.description() else { continue };
        let name = desc.name().to_owned();
        if name.to_lowercase().contains(&want_lc) {
            let sink = DeviceSinkBuilder::from_device(d).and_then(|b| b.open_stream()).map_err(|e| e.to_string())?;
            return Ok((sink, name));
        }
    }
    Err(format!("no output device matches {want:?}"))
}

/// Names of the output devices (for `sound.state`).
pub fn device_names() -> Vec<String> {
    rodio::cpal::default_host()
        .output_devices()
        .map(|ds| ds.filter_map(|d| d.description().ok().map(|x| x.name().to_owned())).collect())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silent_output_still_decodes() {
        let out = Output::silent("test");
        assert!(!out.is_audible());
        let Some(root) = neontv_assets::builtin::root() else { return };
        let wav = root.join("themes/neon-default/sounds/tile_hover.wav");
        out.play(&wav, 0.5, 1.0).unwrap();
        assert!(out.play(Path::new("/nonexistent.wav"), 1.0, 1.0).is_err());
        let bad = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(bad.path(), b"not audio").unwrap();
        assert!(out.play(bad.path(), 1.0, 1.0).is_err());
        assert!(out.music(&wav).unwrap().is_none());
    }
}
