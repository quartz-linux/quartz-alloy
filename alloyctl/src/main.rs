//! alloyctl: command line for alloyd.

use std::process::exit;

use alloy_common::{plain_error, DaemonProxy, Rgb, COLOUR_NAMES};
use clap::{Parser, Subcommand, ValueEnum};
use serde_json::{json, Map, Value};

const GLOWBAR_HELP: &str = "\
  alloyctl glowbar <colour>              whole bar, as rrggbb or a name (red, white, off, ...)
  alloyctl glowbar <segment> <colour>    one segment, counted from 0
  alloyctl glowbar brightness <0-255>
  alloyctl glowbar auto                  give the bar back to the firmware
  alloyctl glowbar off
  alloyctl glowbar mode                  show the modes and their settings
  alloyctl glowbar mode <name> [setting=value ...]
                                         switch mode, for example:
                                         mode wave speed=2 colours=red,0000ff direction=bounce
  alloyctl glowbar preview <name> [setting=value ...] [--seconds n]
                                         try a mode for a few seconds without keeping it
  alloyctl glowbar indicators on|off     a light while notifications are waiting
  alloyctl glowbar reactions on|off      a flash or sweep when a notification arrives
  alloyctl glowbar overlays <json>       set the indicator and reaction settings
  alloyctl glowbar config                show every mode's settings and the overlays, as json
  alloyctl glowbar clear                 forget the waiting notifications";

const PROFILE_HELP: &str = "\
  alloyctl profile                       show the thermal profiles
  alloyctl profile <name>                switch thermal profile
  alloyctl profile show <name>           a profile's rules, as json
  alloyctl profile import <name> <file>  make or replace a custom profile from a json file
  alloyctl profile delete <name>         remove a custom profile";

const TOUCHPAD_HELP: &str = "\
  alloyctl touchpad haptics              show how hard the touchpad clicks
  alloyctl touchpad haptics <0-100>      set it";

#[derive(Parser)]
#[command(
    name = "alloyctl",
    version,
    about = "Controls for the googlebook: thermal profiles, the glow bar and the touchpad"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Temperatures, limits, fans, battery and the glow bar
    Status {
        /// Everything the daemon knows, as json
        #[arg(long)]
        json: bool,
    },
    /// Show, switch or edit thermal profiles
    #[command(after_help = PROFILE_HELP)]
    Profile { args: Vec<String> },
    /// Let the desktop's power profile pick the thermal profile
    Follow { state: Switch },
    /// Show or change which thermal profile each power profile picks
    Map {
        power_profile: Option<String>,
        #[arg(requires = "power_profile")]
        thermal_profile: Option<String>,
    },
    /// Colours, modes and notification lights of the glow bar
    #[command(after_help = GLOWBAR_HELP)]
    Glowbar {
        args: Vec<String>,
        /// How long a preview lasts
        #[arg(long, default_value_t = 5)]
        seconds: u32,
    },
    /// Haptic click strength of the touchpad
    #[command(after_help = TOUCHPAD_HELP)]
    Touchpad { args: Vec<String> },
}

#[derive(Clone, Copy, PartialEq, ValueEnum)]
enum Switch {
    On,
    Off,
}

type Outcome = Result<(), String>;

fn bus(error: zbus::Error) -> String {
    plain_error(&error)
}

fn colour(text: &str) -> Result<Rgb, String> {
    Rgb::from_name(text).ok_or_else(|| {
        let names: Vec<_> = COLOUR_NAMES.iter().map(|(name, _)| *name).collect();
        format!("a colour is rrggbb or one of: {}", names.join(", "))
    })
}

fn parse(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or_default()
}

fn pretty(value: &Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_default()
}

/// turns setting=value words into the json a mode takes, going by the
/// daemon's own description of the mode
fn mode_params(modes: &Value, mode: &str, words: &[String]) -> Result<String, String> {
    let described = modes
        .as_array()
        .into_iter()
        .flatten()
        .find(|m| m["name"] == mode);
    let mut params = Map::new();
    for word in words {
        let (name, text) = word
            .split_once('=')
            .ok_or(format!("{word} should look like setting=value"))?;
        // a mode or setting the daemon doesn't know goes through as text, its refusal says it better
        let kind = described
            .and_then(|m| m["params"].as_array())
            .and_then(|list| list.iter().find(|p| p["name"] == name))
            .map_or("", |p| p["type"].as_str().unwrap_or(""));
        let value = match kind {
            "float" => json!(text
                .parse::<f64>()
                .map_err(|_| format!("{name} is a number"))?),
            "colour" => json!(colour(text)?),
            "colours" => json!(text.split(',').map(colour).collect::<Result<Vec<_>, _>>()?),
            _ => json!(text),
        };
        params.insert(name.to_string(), value);
    }
    Ok(Value::Object(params).to_string())
}

fn show_modes(modes: &Value, config: &Value, current: &str) {
    for mode in modes.as_array().into_iter().flatten() {
        let name = mode["name"].as_str().unwrap_or("");
        println!("{} {name}", if name == current { '*' } else { ' ' });
        for param in mode["params"].as_array().into_iter().flatten() {
            let setting = param["name"].as_str().unwrap_or("");
            let value = match &config["modes"][name][setting] {
                Value::Array(list) => list
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(","),
                Value::String(text) => text.clone(),
                other => other.to_string(),
            };
            let range = match param["type"].as_str() {
                Some("float") => format!("{} to {}", param["min"], param["max"]),
                Some("choice") => {
                    let options = param["options"].as_array().into_iter().flatten();
                    options
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(", ")
                }
                Some("colours") if param["min_count"] == param["max_count"] => {
                    format!("{} colours", param["min_count"])
                }
                Some("colours") => {
                    format!("{} to {} colours", param["min_count"], param["max_count"])
                }
                _ => "a colour".to_string(),
            };
            println!("    {setting}={value}  ({range})");
        }
    }
}

fn show_status(status: &Value) {
    let text = |value: &Value| value.as_str().unwrap_or("").to_string();
    let follows = if status["follow_power_profile"] == true {
        format!(
            "  (follows the power profile, now {})",
            text(&status["power_profile"])
        )
    } else {
        String::new()
    };
    println!(
        "thermal profile  {}{follows}",
        text(&status["thermal_profile"])
    );
    let thermal = &status["thermal"];
    for (name, temp) in thermal["temps"].as_object().into_iter().flatten() {
        println!("{name:<16} {:.1} c", temp.as_f64().unwrap_or(0.0));
    }
    match thermal["cpu_max_khz"].as_f64() {
        Some(khz) => println!("cpu limit        {:.2} ghz", khz / 1e6),
        None => println!("cpu limit        none"),
    }
    match thermal["gpu_max_hz"].as_f64() {
        Some(hz) => println!("gpu limit        {:.0} mhz", hz / 1e6),
        None => println!("gpu limit        none"),
    }
    let fans: Vec<String> = status["fans_rpm"]
        .as_array()
        .into_iter()
        .flatten()
        .map(Value::to_string)
        .collect();
    if !fans.is_empty() {
        println!("fans             {} rpm", fans.join(", "));
    }
    let battery = &status["battery"];
    if battery.is_object() {
        println!(
            "battery          {}%, {}, {:.1} w",
            battery["percent"],
            text(&battery["status"]).to_lowercase(),
            battery["watts"].as_f64().unwrap_or(0.0)
        );
    }
    let bar = &status["glow_bar"];
    let mut line = if bar["segments"] == 0 {
        "no driver".to_string()
    } else if bar["mode"] == "auto" {
        "firmware controlled".to_string()
    } else {
        format!("{}, brightness {}", text(&bar["mode"]), bar["brightness"])
    };
    if let Some(preview) = bar["preview"].as_str() {
        line += &format!(", previewing {preview}");
    }
    if let Some(colours) = bar["colours"].as_array() {
        let part = |c: &Value, i: usize| c[i].as_u64().unwrap_or(0);
        let hex: Vec<String> = colours
            .iter()
            .map(|c| format!("{:02x}{:02x}{:02x}", part(c, 0), part(c, 1), part(c, 2)))
            .collect();
        line += &format!(", {}", hex.join(" "));
    }
    if bar["pending_notifications"].as_u64().unwrap_or(0) > 0 {
        line += &format!(", {} notifications waiting", bar["pending_notifications"]);
    }
    if let Some(error) = bar["error"].as_str() {
        line += &format!(" ({error})");
    }
    println!("glow bar         {line}");
    let touchpad = &status["touchpad"];
    if touchpad["available"] == true {
        println!("touchpad         haptics {}", touchpad["haptics"]);
    }
    let speakers = &status["speakers"];
    if speakers.is_object() {
        println!(
            "speakers         {}, level {}",
            text(&speakers["state"]),
            text(&speakers["gain"])
        );
    }
}

async fn profile(daemon: &DaemonProxy<'_>, args: &[String]) -> Outcome {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args[..] {
        [] => {
            let current = daemon.thermal_profile().await.map_err(bus)?;
            for name in daemon.thermal_profiles().await.map_err(bus)? {
                println!("{} {name}", if name == current { '*' } else { ' ' });
            }
            Ok(())
        }
        ["show", name] => {
            let detail = parse(&daemon.thermal_profiles_detail().await.map_err(bus)?);
            let found = detail
                .as_array()
                .into_iter()
                .flatten()
                .find(|profile| profile["name"] == name);
            println!(
                "{}",
                pretty(found.ok_or(format!("no thermal profile called {name}"))?)
            );
            Ok(())
        }
        ["import", name, file] => {
            let text =
                std::fs::read_to_string(file).map_err(|e| format!("can't read {file}: {e}"))?;
            // `profile show` output can be fed straight back in
            let mut profile = parse(&text);
            if let Some(fields) = profile.as_object_mut() {
                fields.remove("name");
                fields.remove("builtin");
            }
            let text = if profile.is_null() {
                text
            } else {
                profile.to_string()
            };
            daemon
                .set_custom_thermal_profile(name, &text)
                .await
                .map_err(bus)
        }
        ["delete", name] => daemon
            .delete_custom_thermal_profile(name)
            .await
            .map_err(bus),
        [name] => daemon.set_thermal_profile(name).await.map_err(bus),
        _ => Err(PROFILE_HELP.to_string()),
    }
}

async fn glowbar(daemon: &DaemonProxy<'_>, args: &[String], seconds: u32) -> Outcome {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    let enable = |config: &Value, overlay: &str, on: bool| {
        let mut settings = config[overlay].clone();
        settings["enabled"] = json!(on);
        json!({overlay: settings}).to_string()
    };
    match words[..] {
        ["auto"] => daemon.set_glow_bar_auto().await,
        ["off"] => daemon.set_glow_bar_mode("off", "").await,
        ["brightness", level] => {
            let level = level.parse().map_err(|_| "brightness goes from 0 to 255")?;
            daemon.set_glow_bar_brightness(level).await
        }
        ["mode"] => {
            let modes = parse(&daemon.glow_bar_modes().await.map_err(bus)?);
            let config = parse(&daemon.glow_bar_config().await.map_err(bus)?);
            show_modes(&modes, &config, &daemon.glow_bar_mode().await.map_err(bus)?);
            Ok(())
        }
        ["mode", name, ..] | ["preview", name, ..] => {
            let modes = parse(&daemon.glow_bar_modes().await.map_err(bus)?);
            let params = mode_params(&modes, name, &args[2..])?;
            if words[0] == "mode" {
                daemon.set_glow_bar_mode(name, &params).await
            } else {
                daemon.preview_glow_bar(name, &params, seconds).await
            }
        }
        ["indicators" | "reactions", state @ ("on" | "off")] => {
            let config = parse(&daemon.glow_bar_config().await.map_err(bus)?);
            daemon
                .set_glow_bar_overlays(&enable(&config, words[0], state == "on"))
                .await
        }
        ["overlays", settings] => daemon.set_glow_bar_overlays(settings).await,
        ["config"] => {
            println!(
                "{}",
                pretty(&parse(&daemon.glow_bar_config().await.map_err(bus)?))
            );
            Ok(())
        }
        ["clear"] => daemon.clear_pending_notifications().await,
        [one] => {
            let Rgb(r, g, b) = colour(one)?;
            daemon.set_glow_bar_colour(-1, r, g, b).await
        }
        [segment, one] if segment.parse::<i32>().is_ok() => {
            let Rgb(r, g, b) = colour(one)?;
            daemon
                .set_glow_bar_colour(segment.parse().unwrap(), r, g, b)
                .await
        }
        _ => return Err(GLOWBAR_HELP.to_string()),
    }
    .map_err(bus)
}

fn haptic_strength(text: &str) -> Result<u8, String> {
    text.parse()
        .ok()
        .filter(|strength| *strength <= 100)
        .ok_or("haptic strength goes from 0 to 100".to_string())
}

async fn touchpad(daemon: &DaemonProxy<'_>, args: &[String]) -> Outcome {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    match words[..] {
        ["haptics"] => {
            if !daemon.touchpad_haptics_available().await.map_err(bus)? {
                return Err("there's no haptic touchpad here".to_string());
            }
            println!("{}", daemon.touchpad_haptics().await.map_err(bus)?);
            Ok(())
        }
        ["haptics", strength] => daemon
            .set_touchpad_haptics(haptic_strength(strength)?)
            .await
            .map_err(bus),
        _ => Err(TOUCHPAD_HELP.to_string()),
    }
}

async fn run(cli: Cli) -> Outcome {
    let conn = zbus::Connection::system().await.map_err(bus)?;
    // no property cache: this runs one command and leaves
    let daemon = DaemonProxy::builder(&conn)
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await
        .map_err(bus)?;
    match cli.command {
        Command::Status { json } => {
            let status = daemon.get_status().await.map_err(bus)?;
            if json {
                println!("{status}");
            } else {
                show_status(&parse(&status));
            }
            Ok(())
        }
        Command::Profile { args } => profile(&daemon, &args).await,
        Command::Follow { state } => daemon.set_follow_power_profile(state == Switch::On).await.map_err(bus),
        Command::Map { power_profile: Some(power), thermal_profile: Some(thermal) } => {
            daemon.set_power_profile_map(&json!({power: thermal}).to_string()).await.map_err(bus)
        }
        Command::Map { power_profile: Some(_), .. } => {
            Err("say which thermal profile it should pick: alloyctl map <power-profile> <thermal-profile>".to_string())
        }
        Command::Map { .. } => {
            let map = parse(&daemon.power_profile_map().await.map_err(bus)?);
            for (power, thermal) in map.as_object().into_iter().flatten() {
                println!("{power:<12} {}", thermal.as_str().unwrap_or(""));
            }
            Ok(())
        }
        Command::Glowbar { args, seconds } => glowbar(&daemon, &args, seconds).await,
        Command::Touchpad { args } => touchpad(&daemon, &args).await,
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    // rust ignores SIGPIPE, which turns `alloyctl status | head -1` into a panic
    // safety: nothing else is running yet
    unsafe { libc::signal(libc::SIGPIPE, libc::SIG_DFL) };
    if let Err(message) = run(Cli::parse()).await {
        eprintln!("alloyctl: {message}");
        exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_become_typed_json() {
        let modes = json!([{"name": "wave", "params": [
            {"name": "speed", "type": "float"}, {"name": "colours", "type": "colours"},
            {"name": "background", "type": "colour"}, {"name": "direction", "type": "choice"}]}]);
        let words = [
            "speed=2.5",
            "colours=red,#00ff00,0000ff",
            "background=off",
            "direction=left",
        ]
        .map(String::from);
        let params = parse(&mode_params(&modes, "wave", &words).unwrap());
        assert_eq!(
            params,
            json!({"speed": 2.5, "colours": ["#ff0000", "#00ff00", "#0000ff"],
            "background": "#000000", "direction": "left"})
        );
        assert!(mode_params(&modes, "wave", &["speed=fast".to_string()]).is_err());
        assert!(mode_params(&modes, "wave", &["speed".to_string()]).is_err());
        assert!(mode_params(&modes, "wave", &["colours=red,mauve".to_string()]).is_err());
        assert_eq!(mode_params(&modes, "wave", &[]).unwrap(), "{}");
    }

    #[test]
    fn haptic_strength_stays_in_range() {
        assert_eq!(haptic_strength("0"), Ok(0));
        assert_eq!(haptic_strength("100"), Ok(100));
        for bad in ["101", "300", "-1", "half", ""] {
            assert_eq!(
                haptic_strength(bad).unwrap_err(),
                "haptic strength goes from 0 to 100"
            );
        }
    }
}
