//! listens to what's playing, only while alloyd says the glow bar wants it,
//! and sends levels.
//!
//! the listening is a pw-record child on the default sink's monitor. it's a
//! passive stream: it never wakes the sink or keeps it awake, it only gets
//! sound while something else is playing, and it changes no audio setting.

use std::process::Stdio;
use std::time::Duration;

use alloy_common::{DaemonProxy, BUS_NAME, INTERFACE, PATH};
use futures_util::StreamExt;
use tokio::io::AsyncReadExt;
use tokio::process::{Child, Command};
use zbus::fdo;

const RATE: f64 = 48000.0;
// 30 blocks a second
const BLOCK: usize = 1600;
const CHANNELS: usize = 5;

/// turns blocks of samples into levels: overall, then four bands from low
/// to high. they're measured against the loudest it has been lately, so
/// the bar moves the same at any volume.
pub struct Analyser {
    lowpass: [f64; 3],
    /// in db, one for the overall level and one the bands share
    ceiling: [f64; 2],
}

// where the bands split, in hz
const SPLITS: [f64; 3] = [200.0, 800.0, 3200.0];
// how far below its ceiling a channel reads as nothing, in db
const RANGE_DB: f64 = 30.0;
// the ceiling never sinks below this, so hiss isn't blown up to full
const CEILING_FLOOR_DB: f64 = -60.0;
const CEILING_FALL_DB_PER_SECOND: f64 = 1.5;
// music has less in it the higher you go. without a lift the top bands would hardly ever light.
const BAND_LIFT_DB: [f64; 4] = [0.0, 6.0, 12.0, 18.0];

impl Analyser {
    pub fn new() -> Analyser {
        Analyser {
            lowpass: [0.0; 3],
            ceiling: [CEILING_FLOOR_DB; 2],
        }
    }

    pub fn levels(&mut self, samples: &[i16]) -> [u8; CHANNELS] {
        let mut energy = [0.0; CHANNELS];
        for sample in samples {
            let x = *sample as f64 / 32768.0;
            // three one-pole lowpasses, and the bands are what's between them
            for (state, split) in self.lowpass.iter_mut().zip(SPLITS) {
                *state += (1.0 - (-std::f64::consts::TAU * split / RATE).exp()) * (x - *state);
            }
            let [low, mid, high] = self.lowpass;
            let bands = [low, mid - low, high - mid, x - high];
            energy[0] += x * x;
            for (sum, band) in energy[1..].iter_mut().zip(bands) {
                *sum += band * band;
            }
        }
        let count = samples.len().max(1) as f64;
        let mut db = energy.map(|sum| 10.0 * (sum / count).max(1e-12).log10());
        for (band, lift) in db[1..].iter_mut().zip(BAND_LIFT_DB) {
            *band += lift;
        }
        let loudest_band = db[1..].iter().copied().fold(f64::MIN, f64::max);
        let fall = CEILING_FALL_DB_PER_SECOND * samples.len() as f64 / RATE;
        for (ceiling, loudest) in self.ceiling.iter_mut().zip([db[0], loudest_band]) {
            *ceiling = (*ceiling - fall).max(CEILING_FLOOR_DB).max(loudest);
        }
        let mut levels = [0; CHANNELS];
        for (channel, level) in levels.iter_mut().enumerate() {
            let ceiling = self.ceiling[channel.min(1)];
            *level = (((db[channel] - ceiling + RANGE_DB) / RANGE_DB).clamp(0.0, 1.0) * 255.0)
                .round() as u8;
        }
        levels
    }
}

fn start_recorder() -> Option<Child> {
    let recorder = Command::new("pw-record")
        .args([
            "--raw",
            "--format",
            "s16",
            "--rate",
            "48000",
            "--channels",
            "1",
        ])
        .args(["--latency", "20ms"])
        .args([
            "-P",
            "{ stream.capture.sink = true node.passive = true node.name = alloy-agent \
               node.description = \"Glow bar sound reaction\" }",
        ])
        .arg("-")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn();
    recorder
        .inspect_err(|e| eprintln!("alloy-agent: can't start pw-record: {e}"))
        .ok()
}

/// sends levels for as long as the recorder keeps producing sound
async fn report(daemon: &DaemonProxy<'_>, recorder: &mut Child) {
    let Some(mut sound) = recorder.stdout.take() else {
        return;
    };
    let mut analyser = Analyser::new();
    let mut bytes = [0u8; BLOCK * 2];
    let mut quiet_blocks = 0;
    while sound.read_exact(&mut bytes).await.is_ok() {
        let samples: Vec<i16> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| i16::from_le_bytes(*pair))
            .collect();
        let levels = analyser.levels(&samples);
        quiet_blocks = if levels == [0; CHANNELS] {
            quiet_blocks + 1
        } else {
            0
        };
        // say that it went quiet, then say nothing until it isn't
        if quiet_blocks <= 1 {
            let _ = daemon.agent_audio_levels(&levels).await;
        }
    }
}

pub async fn run(daemon: &DaemonProxy<'_>) -> zbus::Result<()> {
    let conn = daemon.inner().connection();
    let properties = fdo::PropertiesProxy::builder(conn)
        .destination(BUS_NAME)?
        .path(PATH)?
        .build()
        .await?;
    let mut changes = properties.receive_properties_changed().await?;
    let mut daemon_owners = daemon.inner().receive_owner_changed().await?;

    let mut wanted = daemon.glow_bar_wants_audio().await.unwrap_or(false);
    loop {
        let mut recorder = if wanted { start_recorder() } else { None };
        let was_wanted = wanted;
        let recorder_ended = {
            let reporting = async {
                match recorder.as_mut() {
                    Some(recorder) => report(daemon, recorder).await,
                    None => std::future::pending().await,
                }
            };
            tokio::pin!(reporting);
            // until alloyd changes its mind or the recorder gives up
            loop {
                tokio::select! {
                    _ = &mut reporting => break true,
                    Some(signal) = changes.next() => {
                        let args = signal.args()?;
                        if args.interface_name().as_str() != INTERFACE {
                            continue;
                        }
                        if let Some(value) = args.changed_properties().get("GlowBarWantsAudio") {
                            wanted = value.downcast_ref::<bool>().unwrap_or(false);
                        }
                    }
                    Some(owner) = daemon_owners.next() => {
                        wanted = owner.is_some() && daemon.glow_bar_wants_audio().await.unwrap_or(false);
                    }
                    else => return Ok(()),
                }
                if wanted != was_wanted {
                    break false;
                }
            }
        };
        if let Some(mut recorder) = recorder {
            // kill() also waits for it, so no zombie is left behind
            let _ = recorder.kill().await;
        }
        if recorder_ended {
            // pipewire went away, give it a moment to come back
            tokio::time::sleep(Duration::from_secs(3)).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(hz: f64, amplitude: f64, blocks: usize) -> Vec<i16> {
        (0..BLOCK * blocks)
            .map(|n| {
                ((std::f64::consts::TAU * hz * n as f64 / RATE).sin() * amplitude * 32767.0) as i16
            })
            .collect()
    }

    fn last_levels(samples: &[i16]) -> [u8; CHANNELS] {
        let mut analyser = Analyser::new();
        samples
            .chunks(BLOCK)
            .map(|block| analyser.levels(block))
            .last()
            .unwrap()
    }

    #[test]
    fn silence_is_nothing() {
        assert_eq!(last_levels(&vec![0; BLOCK * 3]), [0; CHANNELS]);
    }

    #[test]
    fn a_steady_tone_reads_full_at_any_volume() {
        assert_eq!(last_levels(&tone(1000.0, 0.5, 3))[0], 255);
        assert_eq!(last_levels(&tone(1000.0, 0.02, 3))[0], 255);
    }

    #[test]
    fn bands_follow_pitch() {
        let low = last_levels(&tone(60.0, 0.5, 4));
        assert_eq!(low[1], 255);
        let high = last_levels(&tone(9000.0, 0.5, 4));
        assert_eq!(high[4], 255);
        assert!(high[1] < 128);
    }

    #[test]
    fn a_drop_in_volume_shows() {
        let mut analyser = Analyser::new();
        let loud = tone(1000.0, 0.5, 2);
        let soft = tone(1000.0, 0.05, 1);
        for block in loud.chunks(BLOCK) {
            analyser.levels(block);
        }
        // 20 db down from the ceiling, with 30 db of range
        let level = analyser.levels(&soft)[0];
        assert!((80..=90).contains(&level), "{level}");
    }
}
