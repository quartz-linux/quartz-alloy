//! what the daemon tells us, parsed. everything here is lenient on purpose: an older or newer
//! alloyd should cost a missing row, not the whole page.

use alloy_common::Rgb;
use serde::Deserialize;
use serde_json::{Map, Value};

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Status {
    pub power_profile: Option<String>,
    pub glow_bar: Value,
    pub thermal: Option<Thermal>,
    pub fans_rpm: Vec<i64>,
    pub speakers: Option<Speakers>,
    pub battery: Option<Battery>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Thermal {
    pub temps: Map<String, Value>,
    pub cpu_max_khz: Option<f64>,
    pub gpu_max_hz: Option<f64>,
    pub fan_duty: Option<f64>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Speakers {
    pub state: String,
    pub gain: String,
    pub detail: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Battery {
    pub percent: Option<f64>,
    pub status: Option<String>,
    pub watts: Option<f64>,
}

/// the daemon's properties, from one GetAll
#[derive(Clone, Debug, Default)]
pub struct Props {
    pub thermal_profile: String,
    pub thermal_profiles: Vec<String>,
    pub follow_power_profile: bool,
    pub version: Option<String>,
    pub brightness: Option<u32>,
    /// the trackpad's haptic strength, 0 to 100. None without the pad or on an older daemon
    pub haptics: Option<u8>,
    /// None when the daemon is too old to have glow bar modes
    pub glow: Option<Glow>,
    /// desktop power profile -> thermal profile. None on a daemon without the property
    pub power_profile_map: Option<Vec<(String, String)>>,
    /// None when the daemon can't describe or edit profiles
    pub profiles: Option<Vec<Profile>>,
    pub limits: Limits,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Glow {
    pub segments: usize,
    pub mode: String,
    pub modes: Vec<Mode>,
    pub config: GlowConfig,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct GlowConfig {
    pub modes: Map<String, Value>,
    pub indicators: Map<String, Value>,
    pub reactions: Map<String, Value>,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Mode {
    pub name: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub params: Vec<Param>,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Param {
    pub name: String,
    #[serde(default)]
    pub label: String,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub min: Option<f64>,
    #[serde(default)]
    pub max: Option<f64>,
    #[serde(default)]
    pub step: Option<f64>,
    #[serde(default)]
    pub default: Value,
    #[serde(default)]
    pub options: Vec<Value>,
    /// for a colour list: the fewest and most colours it takes
    #[serde(default)]
    pub min_count: Option<usize>,
    #[serde(default)]
    pub max_count: Option<usize>,
}

impl Mode {
    pub fn title(&self) -> String {
        if self.label.is_empty() {
            sentence(&self.name)
        } else {
            self.label.clone()
        }
    }

    /// the saved parameters laid over the defaults, so every parameter has a value
    pub fn values(&self, saved: Option<&Value>) -> Map<String, Value> {
        let mut values = Map::new();
        for param in &self.params {
            let value = saved
                .and_then(|saved| saved.get(&param.name))
                .unwrap_or(&param.default);
            values.insert(param.name.clone(), value.clone());
        }
        values
    }
}

impl Param {
    pub fn title(&self) -> String {
        if self.label.is_empty() {
            sentence(&self.name)
        } else {
            self.label.clone()
        }
    }
}

/// (value, label) pairs. options come as plain strings or as {value, label} objects
pub fn choices(options: &[Value]) -> Vec<(String, String)> {
    options
        .iter()
        .filter_map(|option| match option {
            Value::String(name) => Some((name.clone(), sentence(name))),
            Value::Object(object) => {
                let value = ["value", "name"]
                    .iter()
                    .find_map(|key| object.get(*key)?.as_str())?;
                let label = object.get("label").and_then(Value::as_str);
                Some((
                    value.to_string(),
                    label.map_or_else(|| sentence(value), str::to_string),
                ))
            }
            _ => None,
        })
        .collect()
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct Profile {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub builtin: bool,
    #[serde(default)]
    pub rules: Vec<Rule>,
}

/// one sensor and the steps it walks through as it heats up. step n applies from
/// thresholds[n] and lets go hysteresis[n] below it
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct Rule {
    pub sensor: String,
    #[serde(default)]
    pub thresholds: Vec<f64>,
    #[serde(default)]
    pub hysteresis: Vec<f64>,
    #[serde(default)]
    pub cpu_max_khz: Option<Vec<f64>>,
    #[serde(default)]
    pub gpu_max_hz: Option<Vec<f64>>,
    #[serde(default)]
    pub fan_duty: Option<Vec<f64>>,
    #[serde(default)]
    pub poweroff_at: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(default)]
pub struct Limits {
    pub sensors: Vec<Sensor>,
    pub cpu_khz: Vec<f64>,
    pub gpu_hz: Vec<f64>,
    pub threshold_min: f64,
    pub threshold_max: f64,
    pub hysteresis_min: f64,
    pub hysteresis_max: f64,
    pub poweroff_min: f64,
    pub poweroff_max: f64,
    pub max_rules: usize,
    pub max_steps: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            sensors: Vec::new(),
            cpu_khz: Vec::new(),
            gpu_hz: Vec::new(),
            threshold_min: 40.0,
            threshold_max: 105.0,
            hysteresis_min: 1.0,
            hysteresis_max: 20.0,
            poweroff_min: 70.0,
            poweroff_max: 100.0,
            max_rules: 8,
            max_steps: 8,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct Sensor {
    pub name: String,
    #[serde(default)]
    pub label: String,
}

impl Limits {
    pub fn sensor_label(&self, name: &str) -> String {
        self.sensors
            .iter()
            .find(|sensor| sensor.name == name && !sensor.label.is_empty())
            .map_or_else(|| sentence(name), |sensor| sensor.label.clone())
    }
}

/// "power-saver" or "cpu_hottest" as something to show: "Power saver", "Cpu hottest"
pub fn sentence(name: &str) -> String {
    let spaced = name.replace(['-', '_'], " ");
    let mut chars = spaced.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

pub fn colour(value: &Value) -> Option<Rgb> {
    value.as_str()?.parse().ok()
}

pub fn colours(value: &Value) -> Vec<Rgb> {
    value
        .as_array()
        .map(|list| list.iter().filter_map(colour).collect())
        .unwrap_or_default()
}

/// numbers that went through the daemon and back can differ in the last digits
pub fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(a), Value::Number(b)) => match (a.as_f64(), b.as_f64()) {
            (Some(a), Some(b)) => (a - b).abs() < 1e-6,
            _ => a == b,
        },
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same(a, b))
        }
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len()
                && a.iter()
                    .all(|(key, a)| b.get(key).is_some_and(|b| same(a, b)))
        }
        (Value::String(a), Value::String(b)) => a.eq_ignore_ascii_case(b),
        _ => a == b,
    }
}
