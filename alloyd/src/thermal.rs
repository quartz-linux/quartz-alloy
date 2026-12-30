//! thermal profiles. quartz-thermal does the throttling, this only reads
//! its config, picks its profile and keeps its file of custom profiles.

use std::fs;
use std::io;
use std::path::Path;

use serde_json::{json, Map, Value};

const CONFIG_PATHS: &[&str] = &[
    "/etc/quartz-thermal.toml",
    "/usr/share/quartz-thermal/config.toml",
];
pub const STATE_DIR: &str = "/var/lib/quartz-thermal";
const PROFILE_FILE: &str = "/var/lib/quartz-thermal/profile";
const CUSTOM_FILE: &str = "/var/lib/quartz-thermal/custom.json";

const THRESHOLD_RANGE: (f64, f64) = (40.0, 105.0);
const HYSTERESIS_RANGE: (f64, f64) = (1.0, 20.0);
const POWEROFF_RANGE: (f64, f64) = (70.0, 100.0);
const MAX_RULES: usize = 8;
const MAX_STEPS: usize = 8;

pub fn load_toml(paths: &[&str]) -> toml::Table {
    paths
        .iter()
        .find_map(|path| fs::read_to_string(path).ok())
        .and_then(|text| text.parse().ok())
        .unwrap_or_default()
}

pub fn write_atomic(path: &str, text: &str) -> io::Result<()> {
    if let Some(dir) = Path::new(path).parent() {
        fs::create_dir_all(dir)?;
    }
    let tmp = format!("{path}.tmp");
    fs::write(&tmp, text)?;
    fs::rename(&tmp, path)
}

pub struct Profile {
    pub name: String,
    pub description: String,
    pub builtin: bool,
    pub rules: Vec<Value>,
}

impl Profile {
    fn from(name: &str, body: &Value, builtin: bool) -> Profile {
        Profile {
            name: name.to_string(),
            description: body["description"].as_str().unwrap_or("").to_string(),
            builtin,
            rules: body["rules"].as_array().cloned().unwrap_or_default(),
        }
    }
}

/// what quartz-thermal would see: its config plus the custom file
pub struct Thermal {
    config: toml::Table,
    custom: Map<String, Value>,
}

impl Thermal {
    pub fn load() -> Thermal {
        let custom = fs::read_to_string(CUSTOM_FILE)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        Thermal {
            config: load_toml(CONFIG_PATHS),
            custom,
        }
    }

    fn builtin(&self) -> Option<&toml::Table> {
        self.config.get("profiles")?.as_table()
    }

    fn is_builtin(&self, name: &str) -> bool {
        self.builtin()
            .is_some_and(|profiles| profiles.contains_key(name))
    }

    /// built-ins in the config's order, then the custom ones. a custom
    /// profile with a built-in's name loses to it, like in quartz-thermal.
    pub fn profiles(&self) -> Vec<Profile> {
        let mut out = Vec::new();
        for (name, body) in self.builtin().into_iter().flatten() {
            let body = serde_json::to_value(body).unwrap_or_default();
            out.push(Profile::from(name, &body, true));
        }
        for (name, body) in &self.custom {
            if !self.is_builtin(name) {
                out.push(Profile::from(name, body, false));
            }
        }
        out
    }

    pub fn names(&self) -> Vec<String> {
        self.profiles()
            .into_iter()
            .map(|profile| profile.name)
            .collect()
    }

    pub fn default_profile(&self) -> String {
        self.config
            .get("default_profile")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string()
    }

    pub fn current(&self) -> String {
        let chosen = fs::read_to_string(PROFILE_FILE).unwrap_or_default();
        let chosen = chosen.trim();
        if self.names().iter().any(|name| name == chosen) {
            chosen.to_string()
        } else {
            self.default_profile()
        }
    }

    pub fn set(&self, name: &str) -> Result<(), String> {
        if !self.names().iter().any(|known| known == name) {
            return Err(format!("no thermal profile called {name}"));
        }
        if name != self.current() {
            write_atomic(PROFILE_FILE, &format!("{name}\n"))
                .map_err(|e| format!("can't switch the thermal profile: {e}"))?;
        }
        Ok(())
    }

    pub fn detail(&self) -> Value {
        let profiles = self.profiles().into_iter().map(|profile| {
            json!({"name": profile.name, "description": profile.description,
                   "builtin": profile.builtin, "rules": profile.rules})
        });
        Value::Array(profiles.collect())
    }

    fn sensors(&self) -> Vec<String> {
        match self.config.get("sensors").and_then(|v| v.as_table()) {
            Some(sensors) => sensors.keys().cloned().collect(),
            None => Vec::new(),
        }
    }

    pub fn limits(&self) -> Limits {
        let mut cpu_khz = Vec::new();
        for policy in entries("/sys/devices/system/cpu/cpufreq", |name| {
            name.starts_with("policy")
        }) {
            cpu_khz.extend(numbers(&format!("{policy}/scaling_available_frequencies")));
        }
        let mut gpu_hz = Vec::new();
        for gpu in entries("/sys/class/devfreq", |name| name.ends_with(".gpu")) {
            gpu_hz.extend(numbers(&format!("{gpu}/available_frequencies")));
        }
        for list in [&mut cpu_khz, &mut gpu_hz] {
            list.sort_unstable();
            list.dedup();
        }
        Limits {
            sensors: self.sensors(),
            cpu_khz,
            gpu_hz,
        }
    }

    pub fn save_custom(&mut self, name: &str, text: &str) -> Result<(), String> {
        let name_ok = (1..=24).contains(&name.len())
            && name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        if !name_ok {
            return Err("a profile name is 1 to 24 of a-z, 0-9 and -".to_string());
        }
        if self.is_builtin(name) {
            return Err(format!("{name} is a built-in profile, pick another name"));
        }
        let profile = check_profile(text, &self.limits())?;
        self.custom.insert(name.to_string(), profile);
        self.write_custom()
    }

    pub fn delete_custom(&mut self, name: &str) -> Result<(), String> {
        if self.is_builtin(name) {
            return Err(format!("{name} is a built-in profile, it can't be deleted"));
        }
        if !self.custom.contains_key(name) {
            return Err(format!("no custom profile called {name}"));
        }
        // quartz-thermal falls back by itself, but move first so there's
        // no moment where the chosen profile doesn't exist
        if self.current() == name {
            self.set(&self.default_profile())?;
        }
        self.custom.remove(name);
        self.write_custom()
    }

    fn write_custom(&self) -> Result<(), String> {
        let result = if self.custom.is_empty() {
            match fs::remove_file(CUSTOM_FILE) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            }
        } else {
            let text = serde_json::to_string_pretty(&self.custom).unwrap_or_default();
            write_atomic(CUSTOM_FILE, &(text + "\n"))
        };
        result.map_err(|e| format!("can't save the custom profiles: {e}"))
    }
}

fn entries(dir: &str, wanted: impl Fn(&str) -> bool) -> Vec<String> {
    let mut out = Vec::new();
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        if let Some(name) = entry.file_name().to_str() {
            if wanted(name) {
                out.push(format!("{dir}/{name}"));
            }
        }
    }
    out.sort();
    out
}

fn numbers(path: &str) -> Vec<u64> {
    let text = fs::read_to_string(path).unwrap_or_default();
    text.split_whitespace()
        .filter_map(|word| word.parse().ok())
        .collect()
}

pub struct Limits {
    pub sensors: Vec<String>,
    pub cpu_khz: Vec<u64>,
    pub gpu_hz: Vec<u64>,
}

impl Limits {
    pub fn json(&self) -> Value {
        let sensors: Vec<Value> = self
            .sensors
            .iter()
            .map(|name| json!({"name": name, "label": sensor_label(name)}))
            .collect();
        json!({
            "sensors": sensors,
            "cpu_khz": self.cpu_khz,
            "gpu_hz": self.gpu_hz,
            "threshold_min": THRESHOLD_RANGE.0,
            "threshold_max": THRESHOLD_RANGE.1,
            "hysteresis_min": HYSTERESIS_RANGE.0,
            "hysteresis_max": HYSTERESIS_RANGE.1,
            "poweroff_min": POWEROFF_RANGE.0,
            "poweroff_max": POWEROFF_RANGE.1,
            "max_rules": MAX_RULES,
            "max_steps": MAX_STEPS,
        })
    }
}

fn sensor_label(name: &str) -> String {
    match name {
        "cpu_core0" => "CPU core 0".to_string(),
        "cpu_hottest" => "Hottest CPU sensor".to_string(),
        "skin" => "Case (skin)".to_string(),
        other => other.replace('_', " "),
    }
}

/// a custom profile as sent by a client, checked and cut down to the keys
/// quartz-thermal knows
pub fn check_profile(text: &str, limits: &Limits) -> Result<Value, String> {
    let Ok(Value::Object(profile)) = serde_json::from_str(text) else {
        return Err("a profile is a json object with \"description\" and \"rules\"".to_string());
    };
    if let Some(key) = profile
        .keys()
        .find(|key| !["description", "rules"].contains(&key.as_str()))
    {
        return Err(format!("a profile has no setting called {key}"));
    }
    let description = match profile.get("description") {
        None => "",
        Some(Value::String(text)) if text.chars().count() <= 200 => text,
        Some(_) => return Err("the description is text, 200 characters at most".to_string()),
    };
    let rules = match profile.get("rules") {
        None => &Vec::new(),
        Some(Value::Array(rules)) => rules,
        Some(_) => return Err("rules is a list".to_string()),
    };
    if rules.len() > MAX_RULES {
        return Err(format!("a profile takes {MAX_RULES} rules at most"));
    }
    let mut checked = Vec::new();
    for (index, rule) in rules.iter().enumerate() {
        checked.push(check_rule(rule, limits).map_err(|e| format!("rule {}: {e}", index + 1))?);
    }
    Ok(json!({"description": description, "rules": checked}))
}

fn check_rule(rule: &Value, limits: &Limits) -> Result<Value, String> {
    const KEYS: &[&str] = &[
        "sensor",
        "thresholds",
        "hysteresis",
        "cpu_max_khz",
        "gpu_max_hz",
        "fan_duty",
        "poweroff_at",
    ];
    let rule = rule.as_object().ok_or("a rule is a json object")?;
    if let Some(key) = rule.keys().find(|key| !KEYS.contains(&key.as_str())) {
        return Err(format!("there's no setting called {key}"));
    }
    let sensor = rule.get("sensor").and_then(|v| v.as_str()).unwrap_or("");
    if !limits.sensors.iter().any(|known| known == sensor) {
        return Err(format!(
            "the sensor is one of {}",
            limits.sensors.join(", ")
        ));
    }

    let list = |key: &str| -> Result<Option<Vec<f64>>, String> {
        let Some(value) = rule.get(key) else {
            return Ok(None);
        };
        let numbers: Option<Vec<f64>> = value
            .as_array()
            .and_then(|items| items.iter().map(|item| item.as_f64()).collect());
        numbers
            .map(Some)
            .ok_or(format!("{key} is a list of numbers"))
    };
    let within = |key: &str, values: &[f64], (min, max): (f64, f64)| {
        if values.iter().all(|value| (min..=max).contains(value)) {
            Ok(())
        } else {
            Err(format!("{key} goes from {min} to {max}"))
        }
    };

    let thresholds = list("thresholds")?.ok_or("thresholds is missing")?;
    let steps = thresholds.len();
    if !(1..=MAX_STEPS).contains(&steps) {
        return Err(format!("a rule has 1 to {MAX_STEPS} steps"));
    }
    within("thresholds", &thresholds, THRESHOLD_RANGE)?;
    if thresholds.windows(2).any(|pair| pair[1] <= pair[0]) {
        return Err("each threshold has to be higher than the one before".to_string());
    }
    let hysteresis = list("hysteresis")?.ok_or("hysteresis is missing")?;
    within("hysteresis", &hysteresis, HYSTERESIS_RANGE)?;

    let mut out = json!({"sensor": sensor, "thresholds": thresholds, "hysteresis": hysteresis});
    let mut same_length = vec![("hysteresis", hysteresis.len())];
    let mut acts = false;
    let frequency_range = |known: &[u64]| match (known.first(), known.last()) {
        (Some(low), Some(high)) => Ok((*low as f64, *high as f64)),
        _ => Err("this machine doesn't report its frequencies, so that can't be limited"),
    };
    for (key, known) in [
        ("cpu_max_khz", &limits.cpu_khz),
        ("gpu_max_hz", &limits.gpu_hz),
    ] {
        let Some(values) = list(key)? else { continue };
        within(key, &values, frequency_range(known)?)?;
        if values.windows(2).any(|pair| pair[1] > pair[0]) {
            return Err(format!("{key} can't go up as it gets hotter"));
        }
        same_length.push((key, values.len()));
        // quartz-thermal writes these into sysfs, which wants whole numbers
        out[key] = json!(values
            .iter()
            .map(|value| value.round() as u64)
            .collect::<Vec<_>>());
        acts = true;
    }
    if let Some(values) = list("fan_duty")? {
        within("fan_duty", &values, (0.0, 255.0))?;
        if values.windows(2).any(|pair| pair[1] < pair[0]) {
            return Err("fan_duty can't go down as it gets hotter".to_string());
        }
        same_length.push(("fan_duty", values.len()));
        out["fan_duty"] = json!(values
            .iter()
            .map(|value| value.round() as u64)
            .collect::<Vec<_>>());
        acts = true;
    }
    if let Some((key, _)) = same_length.iter().find(|(_, length)| *length != steps) {
        return Err(format!("{key} needs one entry per threshold, so {steps}"));
    }
    if let Some(value) = rule.get("poweroff_at") {
        let (min, max) = POWEROFF_RANGE;
        match value.as_f64() {
            Some(at) if (min..=max).contains(&at) => out["poweroff_at"] = json!(at),
            _ => return Err(format!("poweroff_at goes from {min} to {max}")),
        }
        acts = true;
    }
    if !acts {
        return Err(
            "it needs at least one of cpu_max_khz, gpu_max_hz, fan_duty or poweroff_at".to_string(),
        );
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limits() -> Limits {
        Limits {
            sensors: vec!["cpu_hottest".to_string(), "skin".to_string()],
            cpu_khz: vec![710400, 1670400, 2976000, 3206400],
            gpu_hz: vec![390000000, 687000000, 1250000000],
        }
    }

    fn rule(rule: Value) -> Result<Value, String> {
        check_profile(&json!({"rules": [rule]}).to_string(), &limits())
    }

    #[test]
    fn a_good_profile_passes() {
        let text = json!({"description": "quiet", "rules": [
            {"sensor": "cpu_hottest", "thresholds": [50, 60.5], "hysteresis": [3, 3],
             "cpu_max_khz": [2976000, 710400], "fan_duty": [100, 255]},
            {"sensor": "skin", "thresholds": [60], "hysteresis": [2], "gpu_max_hz": [687000000],
             "poweroff_at": 80}]});
        let checked = check_profile(&text.to_string(), &limits()).unwrap();
        assert_eq!(checked["description"], "quiet");
        assert_eq!(checked["rules"][0]["cpu_max_khz"], json!([2976000, 710400]));
        assert_eq!(checked["rules"][0]["thresholds"], json!([50.0, 60.5]));
        assert_eq!(checked["rules"][1]["poweroff_at"], json!(80.0));
    }

    #[test]
    fn no_rules_means_no_limits() {
        assert_eq!(
            check_profile("{}", &limits()).unwrap(),
            json!({"description": "", "rules": []})
        );
    }

    #[test]
    fn bad_profiles_are_refused() {
        let base = || {
            json!({"sensor": "skin", "thresholds": [60, 70], "hysteresis": [2, 2],
                             "cpu_max_khz": [2976000, 1670400]})
        };
        let with = |key: &str, value: Value| {
            let mut changed = base();
            changed[key] = value;
            rule(changed).unwrap_err()
        };
        rule(base()).unwrap();
        assert!(with("sensor", json!("gpu")).contains("the sensor is one of cpu_hottest, skin"));
        assert!(with("thresholds", json!([70, 60])).contains("higher than the one before"));
        assert!(with("thresholds", json!([60, 60])).contains("higher than the one before"));
        assert!(with("thresholds", json!([30, 60])).contains("thresholds goes from 40 to 105"));
        assert!(with("thresholds", json!([])).contains("1 to 8 steps"));
        assert!(with("thresholds", json!([60])).contains("one entry per threshold"));
        assert!(with("hysteresis", json!([0, 2])).contains("hysteresis goes from 1 to 20"));
        assert!(with("cpu_max_khz", json!([1670400, 2976000])).contains("can't go up"));
        assert!(
            with("cpu_max_khz", json!([9000000, 2976000])).contains("cpu_max_khz goes from 710400")
        );
        assert!(with("fan_duty", json!([200, 100])).contains("can't go down"));
        assert!(with("fan_duty", json!([0, 300])).contains("fan_duty goes from 0 to 255"));
        assert!(with("poweroff_at", json!(110)).contains("poweroff_at goes from 70 to 100"));
        assert!(with("colour", json!(1)).contains("no setting called colour"));
        assert!(with("thresholds", json!("hot")).contains("list of numbers"));

        let idle = json!({"sensor": "skin", "thresholds": [60], "hysteresis": [2]});
        assert!(rule(idle).unwrap_err().contains("at least one of"));
        assert!(check_profile("[]", &limits()).is_err());
        let many = json!({"rules": vec![base(); 9]}).to_string();
        assert!(check_profile(&many, &limits())
            .unwrap_err()
            .contains("8 rules at most"));
    }
}
