//! a stand-in for alloyd on the session bus, for working on the app away from the laptop
//! or without touching the real bar and profiles:
//!
//!     cargo run --example mock-daemon &
//!     ALLOY_BUS=session cargo run
//!
//! it keeps everything in memory and checks only enough to exercise the app's error paths.

use std::collections::BTreeMap;
use std::time::Instant;

use serde_json::{Map, Value, json};
use zbus::object_server::SignalEmitter;

#[derive(Debug, zbus::DBusError)]
#[zbus(prefix = "org.alloy.Daemon1")]
pub enum MockError {
    #[zbus(error)]
    ZBus(zbus::Error),
    Error(String),
}

fn refuse<T>(message: impl Into<String>) -> Result<T, MockError> {
    Err(MockError::Error(message.into()))
}

pub struct Mock {
    started: Instant,
    profile: String,
    follow: bool,
    power_map: BTreeMap<String, String>,
    custom: BTreeMap<String, Value>,
    brightness: u32,
    mode: String,
    params: Map<String, Value>,
    preview: Option<(String, Value, Instant)>,
    indicators: Value,
    reactions: Value,
    haptics: u8,
}

fn modes() -> Value {
    json!([
        {"name": "auto", "label": "Firmware", "params": []},
        {"name": "off", "label": "Off", "params": []},
        {"name": "static", "label": "Static", "params": [
            {"name": "colours", "label": "Colours", "type": "colours", "min_count": 4, "max_count": 4,
             "default": ["#ffffff", "#ffffff", "#ffffff", "#ffffff"]}]},
        {"name": "rainbow", "label": "Rainbow", "params": [
            {"name": "speed", "label": "Speed", "type": "float", "min": 0.01, "max": 2.0, "default": 0.1},
            {"name": "spread", "label": "Spread", "type": "float", "min": 0.0, "max": 1.0, "default": 0.5},
            {"name": "direction", "label": "Direction", "type": "choice",
             "options": ["right", "left"], "default": "right"}]},
        {"name": "wave", "label": "Wave", "params": [
            {"name": "colours", "label": "Colours", "type": "colours", "min_count": 1, "max_count": 8,
             "default": ["#ff0000", "#0000ff"]},
            {"name": "background", "label": "Background", "type": "colour", "default": "#000000"},
            {"name": "speed", "label": "Speed", "type": "float", "min": 0.1, "max": 10.0, "default": 1.0},
            {"name": "width", "label": "Width", "type": "int", "min": 1, "max": 8, "default": 2},
            {"name": "mirror", "label": "Mirror", "type": "bool", "default": false},
            {"name": "direction", "label": "Direction", "type": "choice",
             "options": ["right", "left", "outward", "inward", "bounce"], "default": "right"}]},
        {"name": "sound", "label": "Sound", "params": [
            {"name": "style", "label": "Style", "type": "choice",
             "options": ["pulse", "meter", "centre", "bands"], "default": "meter"},
            {"name": "colour", "label": "Colour", "type": "colour", "default": "#00a0ff"},
            {"name": "peak_colour", "label": "Peak colour", "type": "colour", "default": "#ff2000"},
            {"name": "sensitivity", "label": "Sensitivity", "type": "float", "min": 0.2, "max": 5.0,
             "default": 1.0}]},
    ])
}

fn builtin_profiles() -> Value {
    json!([
        {"name": "stock", "builtin": true,
         "description": "the table android ships for this laptop: cool and quiet, slower under sustained load",
         "rules": [
            {"sensor": "cpu_core0", "thresholds": [66, 69, 72, 75, 80, 85], "hysteresis": [3, 2, 2, 2, 4, 4],
             "cpu_max_khz": [3206400, 2976000, 2707200, 1920000, 1670400, 710400]},
            {"sensor": "skin", "thresholds": [53, 57, 61, 65, 74, 80], "hysteresis": [4, 3, 3, 3, 5, 4],
             "gpu_max_hz": [1250000000, 1100000000, 925000000, 687000000, 687000000, 390000000],
             "poweroff_at": 82}]},
        {"name": "balanced", "builtin": true,
         "description": "full speed for bursts, uses the fans first, backs off before sitting near 100 C",
         "rules": [
            {"sensor": "cpu_hottest", "thresholds": [75, 80, 84], "hysteresis": [4, 3, 3],
             "fan_duty": [190, 225, 255]},
            {"sensor": "cpu_hottest", "thresholds": [85, 88, 91, 94, 97], "hysteresis": [3, 2, 2, 2, 2],
             "cpu_max_khz": [3206400, 2976000, 2707200, 2188800, 1670400]}]},
        {"name": "performance", "builtin": true,
         "description": "no frequency limits, fans to full early",
         "rules": [
            {"sensor": "cpu_hottest", "thresholds": [70, 78, 85], "hysteresis": [5, 4, 4],
             "fan_duty": [190, 225, 255]}]},
    ])
}

impl Default for Mock {
    fn default() -> Mock {
        let power_map = [
            ("power-saver", "stock"),
            ("balanced", "balanced"),
            ("performance", "performance"),
        ];
        Mock {
            started: Instant::now(),
            profile: "balanced".into(),
            follow: false,
            power_map: power_map
                .iter()
                .map(|(power, thermal)| (power.to_string(), thermal.to_string()))
                .collect(),
            custom: BTreeMap::new(),
            brightness: 200,
            haptics: 50,
            mode: "wave".into(),
            params: Map::new(),
            preview: None,
            indicators: json!({"enabled": true, "keep_expired": true, "max_age_minutes": 60, "rules": [
                {"app": "", "urgency": "critical", "segment": -1, "colour": "#ff2000", "pulse": true},
                {"app": "Signal", "urgency": "any", "segment": 0, "colour": "#3a76f0", "pulse": false},
                {"app": "", "urgency": "any", "segment": 3, "colour": "#00a0ff", "pulse": false}]}),
            reactions: json!({"enabled": true, "style": "sweep", "colour": "#ffffff", "duration": 0.8,
                              "min_urgency": "low"}),
        }
    }
}

impl Mock {
    fn profiles(&self) -> Vec<Value> {
        let mut all = builtin_profiles().as_array().cloned().unwrap_or_default();
        for (name, body) in &self.custom {
            let mut profile = body.clone();
            profile["name"] = json!(name);
            profile["builtin"] = json!(false);
            all.push(profile);
        }
        all
    }

    fn names(&self) -> Vec<String> {
        self.profiles()
            .iter()
            .filter_map(|profile| Some(profile["name"].as_str()?.to_string()))
            .collect()
    }

    fn is_builtin(&self, name: &str) -> bool {
        ["stock", "balanced", "performance"].contains(&name)
    }

    fn mode_params(&self, mode: &str) -> Value {
        let described = modes();
        let spec = described
            .as_array()
            .into_iter()
            .flatten()
            .find(|spec| spec["name"] == mode);
        let mut params = Map::new();
        for param in spec
            .and_then(|spec| spec["params"].as_array())
            .into_iter()
            .flatten()
        {
            let name = param["name"].as_str().unwrap_or_default();
            let saved = self.params.get(mode).and_then(|saved| saved.get(name));
            params.insert(name.to_string(), saved.unwrap_or(&param["default"]).clone());
        }
        Value::Object(params)
    }

    /// nothing like the real animations: just enough that the strip in the app has
    /// something that follows the settings
    fn frame(&self) -> Value {
        let (mode, params) = match &self.preview {
            Some((mode, params, until)) if *until > Instant::now() => {
                (mode.clone(), params.clone())
            }
            _ => (self.mode.clone(), self.mode_params(&self.mode)),
        };
        let hex = |value: &Value| -> [u8; 3] {
            let text = value.as_str().unwrap_or("#000000").trim_start_matches('#');
            let part = |at: usize| {
                u8::from_str_radix(text.get(at..at + 2).unwrap_or("00"), 16).unwrap_or(0)
            };
            [part(0), part(2), part(4)]
        };
        let shift = self.started.elapsed().as_secs() as usize;
        let frame: Vec<[u8; 3]> = match mode.as_str() {
            "auto" => return Value::Null,
            "off" => vec![[0, 0, 0]; 4],
            "rainbow" => {
                let wheel = [[255, 0, 0], [255, 200, 0], [0, 220, 80], [0, 120, 255]];
                (0..4).map(|at| wheel[(at + shift) % 4]).collect()
            }
            "sound" => vec![
                hex(&params["colour"]),
                hex(&params["colour"]),
                [0, 0, 0],
                [0, 0, 0],
            ],
            _ => {
                let colours = params["colours"].as_array().cloned().unwrap_or_default();
                let offset = if mode == "wave" { shift } else { 0 };
                (0..4)
                    .map(|at| {
                        colours
                            .get((at + offset) % colours.len().max(1))
                            .map_or([0, 0, 0], hex)
                    })
                    .collect()
            }
        };
        json!(frame)
    }

    async fn glow_changed(&self, emitter: &SignalEmitter<'_>) -> zbus::Result<()> {
        self.glow_bar_mode_changed(emitter).await?;
        self.glow_bar_config_changed(emitter).await?;
        self.glow_bar_brightness_changed(emitter).await
    }

    async fn profiles_changed(&self, emitter: &SignalEmitter<'_>) -> zbus::Result<()> {
        self.thermal_profile_changed(emitter).await?;
        self.thermal_profiles_changed(emitter).await?;
        self.thermal_profiles_detail_changed(emitter).await
    }
}

#[zbus::interface(name = "org.alloy.Daemon1")]
impl Mock {
    #[zbus(property)]
    fn version(&self) -> String {
        "mock".into()
    }

    #[zbus(property)]
    fn thermal_profile(&self) -> String {
        self.profile.clone()
    }

    #[zbus(property)]
    fn thermal_profiles(&self) -> Vec<String> {
        self.names()
    }

    #[zbus(property)]
    fn follow_power_profile(&self) -> bool {
        self.follow
    }

    #[zbus(property)]
    fn power_profile_map(&self) -> String {
        json!(self.power_map).to_string()
    }

    #[zbus(property)]
    fn thermal_profiles_detail(&self) -> String {
        Value::Array(self.profiles()).to_string()
    }

    #[zbus(property)]
    fn thermal_limits(&self) -> String {
        json!({
            "sensors": [
                {"name": "cpu_core0", "label": "CPU core 0"},
                {"name": "cpu_hottest", "label": "Hottest CPU sensor"},
                {"name": "skin", "label": "Case (skin)"}],
            "cpu_khz": [710400, 1017600, 1228800, 1440000, 1670400, 1920000, 2188800, 2476800,
                        2707200, 2976000, 3206400, 3417600],
            "gpu_hz": [390000000u64, 550000000u64, 687000000u64, 925000000u64, 1100000000u64,
                       1250000000u64],
            "threshold_min": 40, "threshold_max": 105,
            "hysteresis_min": 1, "hysteresis_max": 20,
            "poweroff_min": 70, "poweroff_max": 100,
            "max_rules": 8, "max_steps": 8,
        })
        .to_string()
    }

    #[zbus(property)]
    fn glow_bar_segments(&self) -> u32 {
        4
    }

    #[zbus(property)]
    fn glow_bar_brightness(&self) -> u32 {
        self.brightness
    }

    #[zbus(property)]
    fn glow_bar_mode(&self) -> String {
        self.mode.clone()
    }

    #[zbus(property)]
    fn glow_bar_modes(&self) -> String {
        modes().to_string()
    }

    #[zbus(property)]
    fn glow_bar_config(&self) -> String {
        let mut all = Map::new();
        for mode in modes().as_array().into_iter().flatten() {
            let name = mode["name"].as_str().unwrap_or_default();
            all.insert(name.to_string(), self.mode_params(name));
        }
        json!({"modes": all, "indicators": self.indicators, "reactions": self.reactions})
            .to_string()
    }

    #[zbus(property)]
    fn touchpad_haptics(&self) -> u8 {
        self.haptics
    }

    #[zbus(property)]
    fn touchpad_haptics_available(&self) -> bool {
        true
    }

    async fn set_thermal_profile(
        &mut self,
        name: &str,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> Result<(), MockError> {
        if !self.names().iter().any(|known| known == name) {
            return refuse(format!("no thermal profile called {name}"));
        }
        self.profile = name.to_string();
        Ok(self.thermal_profile_changed(&emitter).await?)
    }

    async fn set_follow_power_profile(
        &mut self,
        follow: bool,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> Result<(), MockError> {
        self.follow = follow;
        Ok(self.follow_power_profile_changed(&emitter).await?)
    }

    async fn set_power_profile_map(
        &mut self,
        json: &str,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> Result<(), MockError> {
        let Ok(map) = serde_json::from_str::<BTreeMap<String, String>>(json) else {
            return refuse("the map is a json object of power profile to thermal profile");
        };
        if let Some(missing) = map.values().find(|name| !self.names().contains(name)) {
            return refuse(format!("no thermal profile called {missing}"));
        }
        self.power_map = map;
        Ok(self.power_profile_map_changed(&emitter).await?)
    }

    async fn set_custom_thermal_profile(
        &mut self,
        name: &str,
        json: &str,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> Result<(), MockError> {
        let name_ok = (1..=24).contains(&name.len())
            && name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        if !name_ok {
            return refuse("a profile name is 1 to 24 of a-z, 0-9 and -");
        }
        if self.is_builtin(name) {
            return refuse(format!("{name} is a built-in profile, pick another name"));
        }
        let Ok(Value::Object(profile)) = serde_json::from_str(json) else {
            return refuse("a profile is a json object with \"description\" and \"rules\"");
        };
        for (index, rule) in profile
            .get("rules")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .enumerate()
        {
            let thresholds = rule["thresholds"].as_array().cloned().unwrap_or_default();
            let rising = thresholds
                .windows(2)
                .all(|pair| pair[1].as_f64() > pair[0].as_f64());
            if thresholds.is_empty() || !rising {
                return refuse(format!(
                    "rule {}: each threshold has to be higher than the one before",
                    index + 1
                ));
            }
        }
        self.custom.insert(name.to_string(), Value::Object(profile));
        Ok(self.profiles_changed(&emitter).await?)
    }

    async fn delete_custom_thermal_profile(
        &mut self,
        name: &str,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> Result<(), MockError> {
        if self.is_builtin(name) {
            return refuse(format!("{name} is a built-in profile, it can't be deleted"));
        }
        if self.custom.remove(name).is_none() {
            return refuse(format!("no custom profile called {name}"));
        }
        if self.profile == name {
            self.profile = "stock".into();
        }
        Ok(self.profiles_changed(&emitter).await?)
    }

    async fn set_glow_bar_mode(
        &mut self,
        mode: &str,
        params_json: &str,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> Result<(), MockError> {
        if !modes()
            .as_array()
            .into_iter()
            .flatten()
            .any(|spec| spec["name"] == mode)
        {
            return refuse(format!("no glow bar mode called {mode}"));
        }
        if !params_json.is_empty() {
            let Ok(Value::Object(params)) = serde_json::from_str(params_json) else {
                return refuse("parameters are a json object");
            };
            if params
                .get("speed")
                .and_then(Value::as_f64)
                .is_some_and(|speed| speed > 10.0)
            {
                return refuse("speed is a number from 0.1 to 10");
            }
            self.params.insert(mode.to_string(), Value::Object(params));
        }
        self.mode = mode.to_string();
        self.preview = None;
        Ok(self.glow_changed(&emitter).await?)
    }

    async fn set_glow_bar_brightness(
        &mut self,
        brightness: u32,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> Result<(), MockError> {
        if brightness > 255 {
            return refuse("brightness goes from 0 to 255");
        }
        self.brightness = brightness;
        Ok(self.glow_changed(&emitter).await?)
    }

    async fn set_glow_bar_auto(
        &mut self,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> Result<(), MockError> {
        self.mode = "auto".into();
        self.preview = None;
        Ok(self.glow_changed(&emitter).await?)
    }

    async fn set_glow_bar_overlays(
        &mut self,
        json: &str,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> Result<(), MockError> {
        let Ok(Value::Object(settings)) = serde_json::from_str(json) else {
            return refuse(
                "overlay settings are a json object with \"indicators\" and \"reactions\"",
            );
        };
        if let Some(indicators) = settings.get("indicators") {
            self.indicators = indicators.clone();
        }
        if let Some(reactions) = settings.get("reactions") {
            self.reactions = reactions.clone();
        }
        Ok(self.glow_bar_config_changed(&emitter).await?)
    }

    fn preview_glow_bar(
        &mut self,
        mode: &str,
        params_json: &str,
        seconds: u32,
    ) -> Result<(), MockError> {
        let Ok(params) = serde_json::from_str(params_json) else {
            return refuse("parameters are a json object");
        };
        let until = Instant::now() + std::time::Duration::from_secs(seconds as u64);
        self.preview = Some((mode.to_string(), params, until));
        Ok(())
    }

    fn clear_pending_notifications(&self) {}

    async fn set_touchpad_haptics(
        &mut self,
        strength: u8,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> Result<(), MockError> {
        self.haptics = strength.min(100);
        Ok(self.touchpad_haptics_changed(&emitter).await?)
    }

    fn get_status(&self) -> String {
        // a slow wobble so the numbers visibly refresh
        let wobble = (self.started.elapsed().as_secs_f64() / 4.0).sin();
        json!({
            "thermal_profile": self.profile,
            "power_profile": "balanced",
            "follow_power_profile": self.follow,
            "glow_bar": {"mode": self.mode, "brightness": self.brightness, "segments": 4,
                         "colours": self.frame(), "pending_notifications": 2, "error": null},
            "thermal": {
                "temps": {"cpu_core0": 71.0 + wobble * 3.0, "cpu_hottest": 78.4 + wobble * 4.0,
                          "skin": 44.2 + wobble},
                "cpu_max_khz": null, "gpu_max_hz": null, "fan_duty": 190},
            "fans_rpm": [5957, 4964],
            "speakers": {"state": "idle", "gain": "protected", "detail": ""},
            "battery": {"percent": 87, "status": "Discharging", "watts": 9.4},
            "touchpad": {"available": true, "haptics": self.haptics},
        })
        .to_string()
    }
}

/// puts the mock on the session bus. it's served for as long as the connection is kept
pub fn serve() -> zbus::Result<zbus::blocking::Connection> {
    zbus::blocking::connection::Builder::session()?
        .name("org.alloy.Daemon")?
        .serve_at("/org/alloy/Daemon", Mock::default())?
        .build()
}

#[allow(dead_code)]
fn main() -> zbus::Result<()> {
    let _connection = serve()?;
    println!("mock alloyd is on the session bus. run the app with ALLOY_BUS=session");
    loop {
        std::thread::park();
    }
}
