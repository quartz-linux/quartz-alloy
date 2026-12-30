//! the glow bar: its settings, and one thread that draws frames and is the
//! only thing that touches the hardware.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::fd::AsRawFd;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use alloy_common::Rgb;
use serde_json::{json, Value};

use crate::modes::{self, Base, Levels, Params};
use crate::overlays::{Indicators, Pending, Reactions, Urgency};

const LIGHTBAR: &str = "/sys/class/chromeos/cros_ec/lightbar";
const FRAME: Duration = Duration::from_millis(33);
// the driver sleeps a writer that comes sooner than this after the last
// one. its default of 50 ms would hold animations to 20 frames a second.
const WRITE_INTERVAL_MSEC: &str = "25";
// if the agent stops talking mid-song the levels would hang where they were
const AUDIO_STALE: Duration = Duration::from_millis(500);
const MAX_PREVIEW_SECONDS: u32 = 60;

const NO_BAR: &str = "there's no glow bar driver on this machine";

#[derive(Clone, PartialEq, Debug)]
enum Output {
    /// the firmware draws
    Auto,
    Frame(Vec<Rgb>),
}

struct Preview {
    mode: String,
    base: Base,
    started: Instant,
    until: Instant,
}

/// a notification the agent says is waiting. the agent keeps listing it
/// until the desktop closes it, so one that was cleared here or got too old
/// stays in the list, hidden, instead of coming back on the next report.
struct Waiting {
    pending: Pending,
    since: Instant,
    cleared: bool,
}

struct Inner {
    segments: usize,
    mode: String,
    brightness: u8,
    params: BTreeMap<String, Params>,
    indicators: Indicators,
    reactions: Reactions,

    base: Base,
    started: Instant,
    preview: Option<Preview>,
    pending: Vec<Waiting>,
    reaction: Option<Instant>,
    heard: Levels,
    heard_at: Instant,
    levels: Levels,
    levels_at: Instant,

    // bumped on every change so the thread never sleeps through one
    generation: u64,
    brightness_dirty: bool,
    rewrite: bool,

    shown: Option<Output>,
    frames_written: u64,
    error: Option<String>,
}

impl Inner {
    fn max_age(&self) -> Option<Duration> {
        let minutes = u64::from(self.indicators.max_age_minutes);
        (minutes > 0).then(|| Duration::from_secs(minutes * 60))
    }

    /// the notifications a light should be on for at `now`
    fn waiting(&self, now: Instant) -> Vec<&Waiting> {
        let max_age = self.max_age();
        let fresh = |old: &&Waiting| max_age.is_none_or(|age| now.duration_since(old.since) < age);
        self.pending
            .iter()
            .filter(|old| self.indicators.enabled && !old.cleared)
            .filter(|old| self.indicators.counts(&old.pending))
            .filter(fresh)
            .collect()
    }
}

pub struct Bar {
    inner: Mutex<Inner>,
    wake: Condvar,
    epoch: Instant,
}

impl Bar {
    /// `saved` is the glow_bar part of the state file, from this daemon or
    /// the python one before it
    pub fn new(saved: &Value) -> Arc<Bar> {
        let segments = fs::read_to_string(format!("{LIGHTBAR}/num_segments"))
            .ok()
            .and_then(|text| text.trim().parse().ok())
            .unwrap_or(0);
        let now = Instant::now();
        let mut params = BTreeMap::new();
        for spec in modes::MODES {
            let kept = saved["modes"][spec.name].as_object();
            let merged =
                modes::merge(spec, kept, &Params::new()).expect("no changes, nothing to refuse");
            params.insert(spec.name.to_string(), merged);
        }
        let mut mode = saved["mode"].as_str().unwrap_or("auto").to_string();
        if mode == "manual" {
            // the python daemon's only other mode, with [[r, g, b], ...]
            mode = "static".to_string();
            let colours: Vec<Value> = saved["colours"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|c| {
                    let part = |i: usize| c[i].as_u64().unwrap_or(0).min(255) as u8;
                    json!(Rgb(part(0), part(1), part(2)))
                })
                .collect();
            let spec = modes::spec("static").unwrap();
            let changes = Params::from_iter([("colours".to_string(), Value::Array(colours))]);
            if let Ok(merged) = modes::merge(spec, None, &changes) {
                params.insert(mode.clone(), merged);
            }
        }
        if modes::spec(&mode).is_err() {
            mode = "auto".to_string();
        }
        let indicators: Indicators =
            serde_json::from_value(saved["indicators"].clone()).unwrap_or_default();
        let indicators = if indicators.check(segments).is_ok() {
            indicators
        } else {
            Indicators::default()
        };
        let reactions: Reactions =
            serde_json::from_value(saved["reactions"].clone()).unwrap_or_default();
        let reactions = if reactions.check().is_ok() {
            reactions
        } else {
            Reactions::default()
        };
        let inner = Inner {
            segments,
            base: Base::build(&mode, &params[&mode]),
            mode,
            brightness: saved["brightness"].as_u64().unwrap_or(255).min(255) as u8,
            params,
            indicators,
            reactions,
            started: now,
            preview: None,
            pending: Vec::new(),
            reaction: None,
            heard: Levels::default(),
            heard_at: now,
            levels: Levels::default(),
            levels_at: now,
            generation: 0,
            brightness_dirty: false,
            rewrite: true,
            shown: None,
            frames_written: 0,
            error: None,
        };
        Arc::new(Bar {
            inner: Mutex::new(inner),
            wake: Condvar::new(),
            epoch: now,
        })
    }

    pub fn start(self: &Arc<Bar>) {
        if self.lock().segments == 0 {
            return;
        }
        if let Err(e) = fs::write(format!("{LIGHTBAR}/interval_msec"), WRITE_INTERVAL_MSEC) {
            eprintln!("glow bar: can't set the write interval: {e}");
        }
        let bar = self.clone();
        std::thread::Builder::new()
            .name("glow-bar".to_string())
            .spawn(move || bar.run())
            .expect("starting the glow bar thread");
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// change something and wake the thread
    fn change<T>(&self, change: impl FnOnce(&mut Inner) -> Result<T, String>) -> Result<T, String> {
        let mut inner = self.lock();
        if inner.segments == 0 {
            return Err(NO_BAR.to_string());
        }
        let result = change(&mut inner);
        inner.generation += 1;
        self.wake.notify_one();
        result
    }

    pub fn set_mode(&self, mode: &str, params_json: &str) -> Result<(), String> {
        let spec = modes::spec(mode)?;
        let changes = modes::parse_params(params_json)?;
        self.change(|inner| {
            let merged = modes::merge(spec, inner.params.get(mode), &changes)?;
            let base = Base::build(mode, &merged);
            // a slider being dragged shouldn't restart the animation each step
            if inner.mode != mode {
                inner.started = Instant::now();
            }
            inner.params.insert(mode.to_string(), merged);
            inner.mode = mode.to_string();
            inner.base = base;
            inner.preview = None;
            Ok(())
        })
    }

    pub fn set_colour(&self, segment: i32, colour: Rgb) -> Result<(), String> {
        self.change(|inner| {
            let last = inner.segments as i32 - 1;
            if !(-1..=last).contains(&segment) {
                return Err(format!(
                    "the bar has segments 0 to {last}, or -1 for all of it"
                ));
            }
            let mut colours = match &inner.base {
                Base::Static(colours) if inner.mode == "static" => colours.clone(),
                _ => match Base::build("static", &inner.params["static"]) {
                    Base::Static(colours) => colours,
                    _ => unreachable!(),
                },
            };
            for (index, slot) in colours.iter_mut().enumerate() {
                if segment < 0 || segment as usize == index {
                    *slot = colour;
                }
            }
            let params = Params::from_iter([("colours".to_string(), json!(colours))]);
            inner.params.insert("static".to_string(), params);
            inner.mode = "static".to_string();
            inner.base = Base::Static(colours);
            inner.preview = None;
            Ok(())
        })
    }

    pub fn set_brightness(&self, brightness: u32) -> Result<(), String> {
        let brightness = u8::try_from(brightness).map_err(|_| "brightness goes from 0 to 255")?;
        self.change(|inner| {
            inner.brightness = brightness;
            inner.brightness_dirty = true;
            Ok(())
        })
    }

    /// takes {"indicators": {...}, "reactions": {...}}. one left out stays as it is.
    pub fn set_overlays(&self, text: &str) -> Result<(), String> {
        let Ok(Value::Object(settings)) = serde_json::from_str(text) else {
            return Err(
                "overlay settings are a json object with \"indicators\" and \"reactions\""
                    .to_string(),
            );
        };
        if let Some(key) = settings
            .keys()
            .find(|key| !["indicators", "reactions"].contains(&key.as_str()))
        {
            return Err(format!("there's no overlay called {key}"));
        }
        self.change(|inner| {
            let mut indicators = inner.indicators.clone();
            let mut reactions = inner.reactions.clone();
            if let Some(value) = settings.get("indicators") {
                indicators = serde_json::from_value(value.clone())
                    .map_err(|e| format!("indicators: {e}"))?;
                indicators.check(inner.segments)?;
            }
            if let Some(value) = settings.get("reactions") {
                reactions =
                    serde_json::from_value(value.clone()).map_err(|e| format!("reactions: {e}"))?;
                reactions.check()?;
            }
            inner.indicators = indicators;
            inner.reactions = reactions;
            Ok(())
        })
    }

    /// shows a mode for a while without saving it. gives back how long.
    pub fn preview(&self, mode: &str, params_json: &str, seconds: u32) -> Result<Duration, String> {
        let spec = modes::spec(mode)?;
        let changes = modes::parse_params(params_json)?;
        if !(1..=MAX_PREVIEW_SECONDS).contains(&seconds) {
            return Err(format!(
                "a preview lasts 1 to {MAX_PREVIEW_SECONDS} seconds"
            ));
        }
        let length = Duration::from_secs(seconds.into());
        self.change(|inner| {
            let merged = modes::merge(spec, inner.params.get(mode), &changes)?;
            let now = Instant::now();
            // same reason as in set_mode: keep the animation's place between previews
            let started = match &inner.preview {
                Some(preview) if preview.mode == mode => preview.started,
                _ => now,
            };
            inner.preview = Some(Preview {
                mode: mode.to_string(),
                base: Base::build(mode, &merged),
                started,
                until: now + length,
            });
            Ok(length)
        })
    }

    pub fn notification(&self, urgency: u32) -> Result<(), String> {
        self.change(|inner| {
            if inner.reactions.wanted_for(Urgency::from_hint(urgency)) {
                inner.reaction = Some(Instant::now());
            }
            Ok(())
        })
    }

    pub fn set_pending(&self, text: &str) -> Result<(), String> {
        let list: Vec<Pending> = serde_json::from_str(text).map_err(|_| {
            "the pending set is a json list of {\"id\", \"app\", \"urgency\", \"expired\"}"
        })?;
        if list.len() > 1000 {
            return Err("that's too many notifications".to_string());
        }
        self.change(|inner| {
            let now = Instant::now();
            let known = |id: u32| inner.pending.iter().find(|old| old.pending.id == id);
            let pending = list.into_iter().map(|pending| {
                let (since, cleared) =
                    known(pending.id).map_or((now, false), |old| (old.since, old.cleared));
                Waiting {
                    pending,
                    since,
                    cleared,
                }
            });
            inner.pending = pending.collect();
            Ok(())
        })
    }

    pub fn clear_pending(&self) -> Result<(), String> {
        self.change(|inner| {
            inner.pending.iter_mut().for_each(|old| old.cleared = true);
            Ok(())
        })
    }

    /// the session that was feeding us ended
    pub fn agent_gone(&self) {
        let _ = self.change(|inner| {
            inner.pending.clear();
            inner.heard = Levels::default();
            Ok(())
        });
    }

    /// first byte is the overall level, the rest are bands from low to high
    pub fn audio_levels(&self, levels: &[u8]) {
        let level = |index: usize| levels.get(index).map_or(0.0, |byte| *byte as f64 / 255.0);
        let _ = self.change(|inner| {
            inner.heard = Levels {
                overall: level(0),
                bands: [level(1), level(2), level(3), level(4)],
            };
            inner.heard_at = Instant::now();
            Ok(())
        });
    }

    /// after a resume the ec may have forgotten what we drew
    pub fn redraw(&self) {
        let _ = self.change(|inner| {
            inner.rewrite = true;
            Ok(())
        });
    }

    pub fn segments(&self) -> u32 {
        self.lock().segments as u32
    }

    pub fn mode(&self) -> String {
        self.lock().mode.clone()
    }

    pub fn brightness(&self) -> u32 {
        self.lock().brightness.into()
    }

    /// whether what's on the bar now listens to sound
    pub fn wants_audio(&self) -> bool {
        let inner = self.lock();
        let base = match &inner.preview {
            Some(preview) if preview.until > Instant::now() => &preview.base,
            _ => &inner.base,
        };
        inner.segments > 0 && matches!(base, Base::Sound { .. })
    }

    pub fn config(&self) -> Value {
        let inner = self.lock();
        json!({"modes": inner.params, "indicators": inner.indicators, "reactions": inner.reactions})
    }

    /// what goes in the state file
    pub fn saved(&self) -> Value {
        let mut saved = self.config();
        let inner = self.lock();
        saved["mode"] = json!(inner.mode);
        saved["brightness"] = json!(inner.brightness);
        saved
    }

    pub fn status(&self) -> Value {
        let inner = self.lock();
        let colours = match &inner.shown {
            Some(Output::Frame(frame)) => {
                json!(frame.iter().map(|c| [c.0, c.1, c.2]).collect::<Vec<_>>())
            }
            _ => Value::Null,
        };
        json!({
            "mode": inner.mode,
            "brightness": inner.brightness,
            "segments": inner.segments,
            "colours": colours,
            "preview": inner.preview.as_ref().map(|preview| preview.mode.clone()),
            "pending_notifications": inner.waiting(Instant::now()).len(),
            "frames_written": inner.frames_written,
            "error": inner.error,
        })
    }

    /// what the bar should show at `now`, and when to look again if nothing
    /// changes before then. None means sleep until something does.
    fn compose(&self, inner: &mut Inner, now: Instant) -> (Output, Option<Instant>) {
        if inner
            .preview
            .as_ref()
            .is_some_and(|preview| preview.until <= now)
        {
            inner.preview = None;
        }
        let mut deadline = inner.preview.as_ref().map(|preview| preview.until);
        let mut sooner =
            |when: Instant| deadline = Some(deadline.map_or(when, |d: Instant| d.min(when)));

        let (base, started) = match &inner.preview {
            Some(preview) => (&preview.base, preview.started),
            None => (&inner.base, inner.started),
        };
        let mut moving = base.moves();
        if let Base::Sound { decay, .. } = base {
            if now.duration_since(inner.heard_at) > AUDIO_STALE {
                inner.heard = Levels::default();
            }
            let fall = now.duration_since(inner.levels_at).as_secs_f64() / decay;
            let settle = |shown: f64, heard: f64| heard.max(shown - fall).max(0.0);
            inner.levels.overall = settle(inner.levels.overall, inner.heard.overall);
            for (shown, heard) in inner.levels.bands.iter_mut().zip(inner.heard.bands) {
                *shown = settle(*shown, heard);
            }
            moving |= inner.levels != Levels::default();
        }
        inner.levels_at = now;
        let mut frame = base.render(
            now.duration_since(started).as_secs_f64(),
            &inner.levels,
            inner.segments,
        );
        let firmware = *base == Base::Auto;
        let mut overlaid = false;

        if inner.indicators.enabled {
            let waiting = inner.waiting(now);
            // the light goes out by itself when the oldest one gets too old
            if let (Some(max_age), Some(oldest)) =
                (inner.max_age(), waiting.iter().map(|old| old.since).min())
            {
                sooner(oldest + max_age);
            }
            let waiting: Vec<&Pending> = waiting.into_iter().map(|old| &old.pending).collect();
            let t = now.duration_since(self.epoch).as_secs_f64();
            let (lit, pulsing) = inner.indicators.paint(&waiting, t, &mut frame);
            overlaid |= lit;
            moving |= pulsing;
        }

        if let Some(began) = inner.reaction {
            let progress = now.duration_since(began).as_secs_f64() / inner.reactions.duration;
            if progress < 1.0 {
                inner.reactions.paint(progress, &mut frame);
                overlaid = true;
                moving = true;
            } else {
                inner.reaction = None;
            }
        }

        // nothing of ours to show over the firmware's own picture: give it back
        let output = if firmware && !overlaid {
            Output::Auto
        } else {
            Output::Frame(frame)
        };
        if moving {
            sooner(now + FRAME);
        }
        (output, deadline)
    }

    fn run(&self) {
        let log_frames = std::env::var_os("ALLOYD_LOG_FRAMES").is_some();
        let mut inner = self.lock();
        loop {
            let seen = inner.generation;
            let (output, deadline) = self.compose(&mut inner, Instant::now());
            let rewrite = std::mem::take(&mut inner.rewrite);
            let drawing = matches!(output, Output::Frame(_));
            // brightness is left alone while the firmware has the bar, unless
            // someone sets it, so it has to be sent whenever we start drawing
            let starting = drawing && (rewrite || !matches!(inner.shown, Some(Output::Frame(_))));
            let brightness = (std::mem::take(&mut inner.brightness_dirty) || starting)
                .then_some(inner.brightness);
            // a brightness write may knock the ec out of its own mode, so say auto again after one
            let previous = if rewrite || (brightness.is_some() && !drawing) {
                None
            } else {
                inner.shown.clone()
            };
            drop(inner);

            let mut result = Ok(());
            if let Some(brightness) = brightness {
                result = write_attribute("brightness", &brightness.to_string());
            }
            let wrote = previous.as_ref() != Some(&output);
            if wrote {
                result = result.and(show(previous.as_ref(), &output));
                if log_frames {
                    eprintln!("glow bar: {output:?}");
                }
            }

            inner = self.lock();
            if wrote {
                inner.frames_written += 1;
            }
            match result {
                Ok(()) => {
                    inner.error = None;
                    inner.shown = Some(output);
                }
                Err(e) => {
                    let text = e.to_string();
                    if inner.error.as_ref() != Some(&text) {
                        eprintln!("glow bar: {text}");
                    }
                    inner.error = Some(text);
                    // so the next frame writes everything again
                    inner.shown = None;
                }
            }
            while inner.generation == seen {
                match deadline {
                    None => inner = self.wake.wait(inner).unwrap_or_else(|p| p.into_inner()),
                    Some(deadline) => {
                        let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                            break;
                        };
                        inner = self
                            .wake
                            .wait_timeout(inner, left)
                            .unwrap_or_else(|p| p.into_inner())
                            .0;
                    }
                }
            }
        }
    }
}

fn write_attribute(attribute: &str, value: &str) -> io::Result<()> {
    let wrap = |e: io::Error| {
        io::Error::new(
            e.kind(),
            format!("can't set the glow bar's {attribute}: {e}"),
        )
    };
    let mut file = OpenOptions::new()
        .write(true)
        .open(format!("{LIGHTBAR}/{attribute}"))
        .map_err(wrap)?;
    file.write_all(value.as_bytes()).map_err(wrap)
}

/// the led_rgb text that turns `previous` into `frame`: only the segments
/// that differ, and one "all of them" entry when the whole bar is one colour
fn led_rgb(previous: Option<&[Rgb]>, frame: &[Rgb]) -> String {
    let changed: Vec<usize> = (0..frame.len())
        .filter(|&i| previous.and_then(|old| old.get(i)) != Some(&frame[i]))
        .collect();
    let quad = |led: usize, c: Rgb| format!("{led} {} {} {}", c.0, c.1, c.2);
    if changed.len() > 1 && frame.iter().all(|c| *c == frame[0]) {
        // the ec takes the segment count as "all of them"
        return quad(frame.len(), frame[0]);
    }
    let quads: Vec<String> = changed.into_iter().map(|i| quad(i, frame[i])).collect();
    quads.join(" ")
}

fn show(previous: Option<&Output>, output: &Output) -> io::Result<()> {
    match output {
        Output::Auto => firmware_control(),
        Output::Frame(frame) => {
            let previous = match previous {
                Some(Output::Frame(old)) => Some(old.as_slice()),
                _ => None,
            };
            let text = led_rgb(previous, frame);
            if text.is_empty() {
                return Ok(());
            }
            write_attribute("led_rgb", &text)
        }
    }
}

/// hands the bar back to the ec's own behaviour.
///
/// the ec rejects the lightbar sequence commands, so this takes the generic
/// led command: EC_CMD_LED_CONTROL version 1, led 7 is the bar, flag bit 1
/// means automatic, and this firmware has 7 colour slots (6, the usual count,
/// is refused).
fn firmware_control() -> io::Result<()> {
    // _IOWR(0xec, 0, struct cros_ec_command)
    const CROS_EC_DEV_IOCXCMD: libc::c_ulong = 0xc014ec00;
    let wrap = |e: io::Error| io::Error::new(e.kind(), format!("can't reach the ec: {e}"));

    // struct cros_ec_command: version, command, outsize, insize, result, then the data
    let mut command = Vec::new();
    for word in [1u32, 0x29, 9, 7, 0] {
        command.extend_from_slice(&word.to_le_bytes());
    }
    command.extend_from_slice(&[7, 2]);
    command.extend_from_slice(&[0; 7]);

    let device = OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/cros_ec")
        .map_err(wrap)?;
    // safety: the buffer is the header plus the larger of the two data sizes, which is all the driver touches
    if unsafe {
        libc::ioctl(
            device.as_raw_fd(),
            CROS_EC_DEV_IOCXCMD,
            command.as_mut_ptr(),
        )
    } < 0
    {
        return Err(wrap(io::Error::last_os_error()));
    }
    let result = u32::from_le_bytes(command[16..20].try_into().unwrap());
    if result != 0 {
        return Err(io::Error::other(format!("the ec answered {result}")));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const RED: Rgb = Rgb(255, 0, 0);
    const BLUE: Rgb = Rgb(0, 0, 255);

    #[test]
    fn writes_only_what_changed() {
        assert_eq!(
            led_rgb(None, &[RED, BLUE, RED, BLUE]),
            "0 255 0 0 1 0 0 255 2 255 0 0 3 0 0 255"
        );
        assert_eq!(led_rgb(None, &[RED; 4]), "4 255 0 0");
        assert_eq!(
            led_rgb(Some(&[RED, RED, RED, BLUE]), &[RED; 4]),
            "3 255 0 0"
        );
        assert_eq!(
            led_rgb(Some(&[RED, RED, BLUE, BLUE]), &[RED; 4]),
            "4 255 0 0"
        );
        assert_eq!(
            led_rgb(Some(&[RED; 4]), &[RED, BLUE, RED, RED]),
            "1 0 0 255"
        );
        assert_eq!(led_rgb(Some(&[RED; 4]), &[RED; 4]), "");
    }

    fn bar(saved: Value) -> Arc<Bar> {
        let bar = Bar::new(&saved);
        // tests run where there's no lightbar
        bar.lock().segments = 4;
        bar
    }

    fn frame_at(bar: &Bar, later: Duration) -> (Output, Option<Instant>) {
        let mut inner = bar.lock();
        let now = inner.started + later;
        bar.compose(&mut inner, now)
    }

    #[test]
    fn still_modes_need_no_timer() {
        let bar = bar(json!({}));
        assert_eq!(frame_at(&bar, Duration::ZERO), (Output::Auto, None));
        bar.set_mode("off", "").unwrap();
        assert_eq!(
            frame_at(&bar, Duration::ZERO),
            (Output::Frame(vec![Rgb::BLACK; 4]), None)
        );
        bar.set_colour(1, RED).unwrap();
        let (output, deadline) = frame_at(&bar, Duration::from_secs(5));
        assert_eq!(
            output,
            Output::Frame(vec![
                Rgb(255, 255, 255),
                RED,
                Rgb(255, 255, 255),
                Rgb(255, 255, 255)
            ])
        );
        assert_eq!(deadline, None);
        assert_eq!(bar.mode(), "static");
        // quiet sound mode is still too
        bar.set_mode("sound", "").unwrap();
        assert_eq!(frame_at(&bar, Duration::from_secs(1)).1, None);
        assert!(bar.wants_audio());
    }

    #[test]
    fn moving_modes_ask_for_the_next_frame() {
        let bar = bar(json!({}));
        bar.set_mode("rainbow", r#"{"speed": 1}"#).unwrap();
        let (_, deadline) = frame_at(&bar, Duration::from_secs(1));
        let started = bar.lock().started;
        assert_eq!(deadline, Some(started + Duration::from_secs(1) + FRAME));
    }

    #[test]
    fn sound_decays_then_stops() {
        let bar = bar(json!({}));
        bar.set_mode("sound", r#"{"style": "pulse", "decay": 1.0}"#)
            .unwrap();
        bar.audio_levels(&[255, 0, 0, 0, 0]);
        let heard_at = bar.lock().heard_at;
        let at = |millis: u64| {
            let mut inner = bar.lock();
            bar.compose(&mut inner, heard_at + Duration::from_millis(millis))
        };
        assert!(at(0).1.is_some());
        // the agent went quiet without saying so: the level falls away and the timer stops
        assert!(at(600).1.is_some());
        let (output, deadline) = at(1700);
        assert_eq!(output, Output::Frame(vec![Rgb::BLACK; 4]));
        assert_eq!(deadline, None);
    }

    #[test]
    fn overlays_borrow_the_bar_from_the_firmware() {
        let bar = bar(json!({}));
        bar.set_overlays(r##"{"indicators": {"enabled": true, "max_age_minutes": 10,
            "rules": [{"segment": 2, "colour": "#0000ff"}]}, "reactions": {"enabled": true, "style": "flash",
            "duration": 1.0, "colour": "#ff0000"}}"##)
            .unwrap();
        assert_eq!(frame_at(&bar, Duration::ZERO).0, Output::Auto);

        bar.set_pending(r#"[{"id": 1, "app": "Mail", "urgency": 1}]"#)
            .unwrap();
        let since = bar.lock().pending[0].since;
        let at = |later: Duration| {
            let mut inner = bar.lock();
            bar.compose(&mut inner, since + later)
        };
        let (output, deadline) = at(Duration::from_secs(1));
        assert_eq!(
            output,
            Output::Frame(vec![Rgb::BLACK, Rgb::BLACK, BLUE, Rgb::BLACK])
        );
        // nothing to animate, only the day it gets too old to care about
        assert_eq!(deadline, Some(since + Duration::from_secs(600)));

        bar.notification(1).unwrap();
        let began = bar.lock().reaction.unwrap();
        let mut inner = bar.lock();
        let (output, deadline) = bar.compose(&mut inner, began);
        assert_eq!(output, Output::Frame(vec![RED; 4]));
        assert_eq!(deadline, Some(began + FRAME));
        let (output, _) = bar.compose(&mut inner, began + Duration::from_secs(2));
        assert_eq!(
            output,
            Output::Frame(vec![Rgb::BLACK, Rgb::BLACK, BLUE, Rgb::BLACK])
        );
        drop(inner);

        assert_eq!(at(Duration::from_secs(601)), (Output::Auto, None));
        // the agent still lists it, and that doesn't bring the light back
        bar.set_pending(r#"[{"id": 1, "app": "Mail", "urgency": 1}]"#)
            .unwrap();
        assert_eq!(at(Duration::from_secs(602)), (Output::Auto, None));

        bar.set_pending(r#"[{"id": 1}, {"id": 2}]"#).unwrap();
        bar.clear_pending().unwrap();
        bar.set_pending(r#"[{"id": 1}, {"id": 2}, {"id": 3}]"#)
            .unwrap();
        let inner = bar.lock();
        let ids: Vec<u32> = inner
            .waiting(Instant::now())
            .iter()
            .map(|old| old.pending.id)
            .collect();
        assert_eq!(ids, [3]);
    }

    #[test]
    fn previews_end_and_save_nothing() {
        let bar = bar(json!({}));
        bar.set_mode("off", "").unwrap();
        let before = bar.saved();
        bar.preview("breathe", r#"{"period": 2}"#, 3).unwrap();
        assert!(bar.preview("breathe", "", 0).is_err());
        assert!(bar.preview("breathe", r#"{"period": 200}"#, 3).is_err());
        assert_eq!(bar.saved(), before);
        assert_eq!(bar.mode(), "off");
        let until = bar.lock().preview.as_ref().unwrap().until;
        let mut inner = bar.lock();
        assert!(
            matches!(bar.compose(&mut inner, until - Duration::from_secs(1)).1, Some(next) if next < until)
        );
        assert_eq!(
            bar.compose(&mut inner, until),
            (Output::Frame(vec![Rgb::BLACK; 4]), None)
        );
    }

    #[test]
    fn settings_survive_a_restart() {
        let first = bar(json!({}));
        first
            .set_mode("wave", r##"{"speed": 2.5, "colours": ["#00ff00"]}"##)
            .unwrap();
        first.set_brightness(90).unwrap();
        first
            .set_overlays(r#"{"reactions": {"enabled": true}}"#)
            .unwrap();
        let saved = first.saved();
        let second = bar(saved.clone());
        assert_eq!(second.saved(), saved);
        assert_eq!(second.mode(), "wave");
        assert_eq!(second.brightness(), 90);
        assert_eq!(second.config()["modes"]["wave"]["speed"], json!(2.5));
        assert_eq!(second.lock().base, first.lock().base);
    }

    #[test]
    fn the_python_daemons_state_is_understood() {
        let old = json!({"mode": "manual", "brightness": 120,
                         "colours": [[255, 0, 0], [0, 0, 255], [255, 0, 0], [0, 0, 255]]});
        let migrated = bar(old);
        assert_eq!(migrated.mode(), "static");
        assert_eq!(migrated.brightness(), 120);
        assert_eq!(
            migrated.lock().base,
            Base::Static(vec![RED, BLUE, RED, BLUE])
        );
        assert_eq!(bar(json!({"mode": "auto"})).mode(), "auto");
        assert_eq!(bar(json!({"mode": "disco"})).mode(), "auto");
    }

    #[test]
    fn bad_requests_are_refused_in_plain_words() {
        let bar = bar(json!({}));
        assert!(bar
            .set_mode("disco", "")
            .unwrap_err()
            .starts_with("no glow bar mode called disco"));
        assert_eq!(
            bar.set_brightness(256).unwrap_err(),
            "brightness goes from 0 to 255"
        );
        assert_eq!(
            bar.set_colour(4, RED).unwrap_err(),
            "the bar has segments 0 to 3, or -1 for all of it"
        );
        assert!(bar
            .set_overlays(r#"{"sparkles": {}}"#)
            .unwrap_err()
            .contains("no overlay called sparkles"));
        assert!(bar
            .set_overlays(r#"{"indicators": {"rules": [{"segment": 9}]}}"#)
            .is_err());
        assert!(bar.set_pending("{}").is_err());
        assert_eq!(bar.mode(), "auto");
        let none = Bar::new(&json!({}));
        none.lock().segments = 0;
        assert_eq!(none.set_mode("off", "").unwrap_err(), NO_BAR);
    }
}
