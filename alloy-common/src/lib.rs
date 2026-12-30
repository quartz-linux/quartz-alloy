//! what alloyd's clients share: the bus names, a typed proxy and the colour type.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

pub const BUS_NAME: &str = "org.alloy.Daemon";
pub const PATH: &str = "/org/alloy/Daemon";
pub const INTERFACE: &str = "org.alloy.Daemon1";
pub const ERROR_NAME: &str = "org.alloy.Daemon1.Error";

#[zbus::proxy(
    interface = "org.alloy.Daemon1",
    default_service = "org.alloy.Daemon",
    default_path = "/org/alloy/Daemon"
)]
pub trait Daemon {
    #[zbus(property)]
    fn thermal_profile(&self) -> zbus::Result<String>;
    #[zbus(property)]
    fn thermal_profiles(&self) -> zbus::Result<Vec<String>>;
    /// json: [{"name", "description", "builtin", "rules": [...]}, ...]
    #[zbus(property)]
    fn thermal_profiles_detail(&self) -> zbus::Result<String>;
    /// json: what a custom profile may contain on this machine
    #[zbus(property)]
    fn thermal_limits(&self) -> zbus::Result<String>;
    #[zbus(property)]
    fn follow_power_profile(&self) -> zbus::Result<bool>;
    /// json: {"power-saver": "stock", ...}
    #[zbus(property)]
    fn power_profile_map(&self) -> zbus::Result<String>;
    #[zbus(property)]
    fn glow_bar_segments(&self) -> zbus::Result<u32>;
    #[zbus(property)]
    fn glow_bar_brightness(&self) -> zbus::Result<u32>;
    #[zbus(property)]
    fn glow_bar_mode(&self) -> zbus::Result<String>;
    #[zbus(property)]
    fn glow_bar_modes(&self) -> zbus::Result<String>;
    #[zbus(property)]
    fn glow_bar_config(&self) -> zbus::Result<String>;
    #[zbus(property)]
    fn glow_bar_wants_audio(&self) -> zbus::Result<bool>;
    /// 0 to 100
    #[zbus(property)]
    fn touchpad_haptics(&self) -> zbus::Result<u8>;
    #[zbus(property)]
    fn touchpad_haptics_available(&self) -> zbus::Result<bool>;

    fn set_thermal_profile(&self, name: &str) -> zbus::Result<()>;
    fn set_follow_power_profile(&self, follow: bool) -> zbus::Result<()>;
    fn set_power_profile_map(&self, json: &str) -> zbus::Result<()>;
    fn set_custom_thermal_profile(&self, name: &str, json: &str) -> zbus::Result<()>;
    fn delete_custom_thermal_profile(&self, name: &str) -> zbus::Result<()>;
    fn set_glow_bar_mode(&self, mode: &str, params_json: &str) -> zbus::Result<()>;
    fn set_glow_bar_brightness(&self, brightness: u32) -> zbus::Result<()>;
    fn set_glow_bar_colour(&self, segment: i32, red: u8, green: u8, blue: u8) -> zbus::Result<()>;
    fn set_glow_bar_auto(&self) -> zbus::Result<()>;
    fn set_glow_bar_overlays(&self, json: &str) -> zbus::Result<()>;
    fn preview_glow_bar(&self, mode: &str, params_json: &str, seconds: u32) -> zbus::Result<()>;
    fn clear_pending_notifications(&self) -> zbus::Result<()>;
    fn set_touchpad_haptics(&self, strength: u8) -> zbus::Result<()>;
    fn get_status(&self) -> zbus::Result<String>;

    fn agent_notification(&self, app: &str, urgency: u32) -> zbus::Result<()>;
    fn agent_pending(&self, json: &str) -> zbus::Result<()>;
    // sent many times a second, so nobody waits for an answer
    #[zbus(no_reply)]
    fn agent_audio_levels(&self, levels: &[u8]) -> zbus::Result<()>;
}

/// the message of a bus error without the error name in front
pub fn plain_error(error: &zbus::Error) -> String {
    match error {
        zbus::Error::MethodError(_, Some(message), _) => message.clone(),
        other => other.to_string(),
    }
}

/// a colour, "#rrggbb" on the bus and in json
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rgb(pub u8, pub u8, pub u8);

pub const COLOUR_NAMES: &[(&str, Rgb)] = &[
    ("off", Rgb(0, 0, 0)),
    ("white", Rgb(255, 255, 255)),
    ("red", Rgb(255, 0, 0)),
    ("green", Rgb(0, 255, 0)),
    ("blue", Rgb(0, 0, 255)),
    ("yellow", Rgb(255, 255, 0)),
    ("cyan", Rgb(0, 255, 255)),
    ("magenta", Rgb(255, 0, 255)),
    ("orange", Rgb(255, 96, 0)),
    ("purple", Rgb(128, 0, 255)),
    ("pink", Rgb(255, 64, 128)),
];

impl Rgb {
    pub const BLACK: Rgb = Rgb(0, 0, 0);

    /// like from_str, and also takes the names in COLOUR_NAMES
    pub fn from_name(text: &str) -> Option<Rgb> {
        let lower = text.to_ascii_lowercase();
        COLOUR_NAMES
            .iter()
            .find(|(name, _)| *name == lower)
            .map(|(_, colour)| *colour)
            .or_else(|| text.parse().ok())
    }
}

impl FromStr for Rgb {
    type Err = String;

    fn from_str(text: &str) -> Result<Rgb, String> {
        let hex = text.strip_prefix('#').unwrap_or(text);
        if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(format!("{text} isn't a colour, those look like #rrggbb"));
        }
        let part = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).unwrap();
        Ok(Rgb(part(0), part(2), part(4)))
    }
}

impl fmt::Display for Rgb {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "#{:02x}{:02x}{:02x}", self.0, self.1, self.2)
    }
}

impl Serialize for Rgb {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Rgb {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Rgb, D::Error> {
        String::deserialize(deserializer)?
            .parse()
            .map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_parse_and_print() {
        assert_eq!("#ff6000".parse(), Ok(Rgb(255, 96, 0)));
        assert_eq!("0000FF".parse(), Ok(Rgb(0, 0, 255)));
        assert!("#12345".parse::<Rgb>().is_err());
        assert!("#gg0000".parse::<Rgb>().is_err());
        assert_eq!(Rgb(1, 2, 255).to_string(), "#0102ff");
        assert_eq!(Rgb::from_name("Orange"), Some(Rgb(255, 96, 0)));
    }
}
