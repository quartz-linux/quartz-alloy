//! the glow bar's base modes: what parameters each takes and what it draws.

use std::f64::consts::PI;

use alloy_common::Rgb;
use serde_json::{json, Map, Value};

pub type Params = Map<String, Value>;

pub enum Kind {
    Float(f64, f64),
    Colour,
    /// a list of colours, with the fewest and most entries it takes
    Colours(usize, usize),
    Choice(&'static [&'static str]),
}

pub struct Param {
    pub name: &'static str,
    pub label: &'static str,
    pub kind: Kind,
    /// json text
    pub default: &'static str,
}

pub struct ModeSpec {
    pub name: &'static str,
    pub label: &'static str,
    pub params: &'static [Param],
}

const fn param(
    name: &'static str,
    label: &'static str,
    kind: Kind,
    default: &'static str,
) -> Param {
    Param {
        name,
        label,
        kind,
        default,
    }
}

const DIRECTIONS: &[&str] = &["right", "left", "outward", "inward", "bounce"];

pub static MODES: &[ModeSpec] = &[
    ModeSpec {
        name: "auto",
        label: "Firmware",
        params: &[],
    },
    ModeSpec {
        name: "off",
        label: "Off",
        params: &[],
    },
    ModeSpec {
        name: "static",
        label: "Static",
        params: &[param(
            "colours",
            "Colours",
            Kind::Colours(4, 4),
            r##"["#ffffff","#ffffff","#ffffff","#ffffff"]"##,
        )],
    },
    ModeSpec {
        name: "rainbow",
        label: "Rainbow",
        params: &[
            // times round the colour wheel per second
            param("speed", "Speed", Kind::Float(0.01, 2.0), "0.1"),
            // how much of the colour wheel the bar shows at once
            param("spread", "Spread", Kind::Float(0.0, 1.0), "0.5"),
            param("saturation", "Saturation", Kind::Float(0.0, 1.0), "1.0"),
            param(
                "direction",
                "Direction",
                Kind::Choice(&["right", "left"]),
                r#""right""#,
            ),
        ],
    },
    ModeSpec {
        name: "wave",
        label: "Wave",
        params: &[
            param(
                "colours",
                "Colours",
                Kind::Colours(1, 8),
                r##"["#ff0000","#0000ff"]"##,
            ),
            param("background", "Background", Kind::Colour, r##""#000000""##),
            // passes along the bar per second
            param("speed", "Speed", Kind::Float(0.1, 10.0), "1.0"),
            // in segments
            param("width", "Width", Kind::Float(0.5, 8.0), "2.0"),
            param(
                "direction",
                "Direction",
                Kind::Choice(DIRECTIONS),
                r#""right""#,
            ),
        ],
    },
    ModeSpec {
        name: "breathe",
        label: "Breathe",
        params: &[
            param(
                "colours",
                "Colours",
                Kind::Colours(1, 8),
                r##"["#ffffff"]"##,
            ),
            // seconds per breath
            param("period", "Period", Kind::Float(1.0, 30.0), "4.0"),
            param("low", "Lowest level", Kind::Float(0.0, 1.0), "0.0"),
        ],
    },
    ModeSpec {
        name: "sound",
        label: "Sound",
        params: &[
            param(
                "style",
                "Style",
                Kind::Choice(&["pulse", "meter", "centre", "bands"]),
                r#""meter""#,
            ),
            param("colour", "Colour", Kind::Colour, r##""#00a0ff""##),
            param("peak_colour", "Peak colour", Kind::Colour, r##""#ff2000""##),
            param("sensitivity", "Sensitivity", Kind::Float(0.2, 5.0), "1.0"),
            // seconds to fall from full to nothing
            param("decay", "Decay", Kind::Float(0.05, 2.0), "0.4"),
        ],
    },
];

pub fn spec(name: &str) -> Result<&'static ModeSpec, String> {
    MODES.iter().find(|mode| mode.name == name).ok_or_else(|| {
        let names: Vec<_> = MODES.iter().map(|mode| mode.name).collect();
        format!(
            "no glow bar mode called {name}, there's {}",
            names.join(", ")
        )
    })
}

fn default_of(param: &Param) -> Value {
    serde_json::from_str(param.default).expect("a mode's default is valid json")
}

/// the GlowBarModes property: enough for a client to build its controls
pub fn describe() -> Value {
    let modes = MODES.iter().map(|mode| {
        let params: Vec<Value> = mode.params.iter().map(describe_param).collect();
        json!({"name": mode.name, "label": mode.label, "params": params})
    });
    Value::Array(modes.collect())
}

fn describe_param(param: &Param) -> Value {
    let mut out = json!({"name": param.name, "label": param.label, "default": default_of(param)});
    match param.kind {
        Kind::Float(min, max) => {
            out["type"] = json!("float");
            out["min"] = json!(min);
            out["max"] = json!(max);
        }
        Kind::Colour => out["type"] = json!("colour"),
        Kind::Colours(min, max) => {
            out["type"] = json!("colours");
            out["min_count"] = json!(min);
            out["max_count"] = json!(max);
        }
        Kind::Choice(options) => {
            out["type"] = json!("choice");
            out["options"] = json!(options);
        }
    }
    out
}

fn check(param: &Param, value: &Value) -> Result<(), String> {
    let name = param.name;
    match param.kind {
        Kind::Float(min, max) => match value.as_f64() {
            Some(number) if (min..=max).contains(&number) => Ok(()),
            _ => Err(format!("{name} is a number from {min} to {max}")),
        },
        Kind::Colour => colour(value)
            .map(|_| ())
            .map_err(|e| format!("{name}: {e}")),
        Kind::Colours(min, max) => {
            let list = value
                .as_array()
                .ok_or(format!("{name} is a list of colours"))?;
            if !(min..=max).contains(&list.len()) {
                return Err(if min == max {
                    format!("{name} takes {min} colours")
                } else {
                    format!("{name} takes {min} to {max} colours")
                });
            }
            list.iter()
                .try_for_each(|c| colour(c).map(|_| ()).map_err(|e| format!("{name}: {e}")))
        }
        Kind::Choice(options) => match value.as_str() {
            Some(text) if options.contains(&text) => Ok(()),
            _ => Err(format!("{name} is one of {}", options.join(", "))),
        },
    }
}

fn colour(value: &Value) -> Result<Rgb, String> {
    value
        .as_str()
        .ok_or("a colour is text like #rrggbb".to_string())?
        .parse()
}

/// `saved` with `changes` laid over it. anything missing or no longer valid
/// in `saved` falls back to the default, anything wrong in `changes` is an error.
pub fn merge(spec: &ModeSpec, saved: Option<&Params>, changes: &Params) -> Result<Params, String> {
    if let Some(unknown) = changes
        .keys()
        .find(|key| spec.params.iter().all(|p| p.name != *key))
    {
        return Err(format!(
            "the {} mode has no setting called {unknown}",
            spec.name
        ));
    }
    let mut out = Params::new();
    for param in spec.params {
        let value = match changes.get(param.name) {
            Some(value) => {
                check(param, value)?;
                value.clone()
            }
            None => saved
                .and_then(|saved| saved.get(param.name))
                .filter(|value| check(param, value).is_ok())
                .cloned()
                .unwrap_or_else(|| default_of(param)),
        };
        out.insert(param.name.to_string(), value);
    }
    Ok(out)
}

pub fn parse_params(text: &str) -> Result<Params, String> {
    if text.trim().is_empty() {
        return Ok(Params::new());
    }
    match serde_json::from_str(text) {
        Ok(Value::Object(map)) => Ok(map),
        _ => Err("a mode's settings are a json object, like {\"speed\": 2}".to_string()),
    }
}

/// what the audio side knows right now, each 0 to 1
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct Levels {
    pub overall: f64,
    pub bands: [f64; 4],
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Direction {
    Right,
    Left,
    Outward,
    Inward,
    Bounce,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum SoundStyle {
    Pulse,
    Meter,
    Centre,
    Bands,
}

/// a mode with its settings, ready to draw
#[derive(Clone, PartialEq, Debug)]
pub enum Base {
    Auto,
    Off,
    Static(Vec<Rgb>),
    Rainbow {
        speed: f64,
        spread: f64,
        saturation: f64,
        direction: Direction,
    },
    Wave {
        colours: Vec<Rgb>,
        background: Rgb,
        speed: f64,
        width: f64,
        direction: Direction,
    },
    Breathe {
        colours: Vec<Rgb>,
        period: f64,
        low: f64,
    },
    Sound {
        style: SoundStyle,
        colour: Rgb,
        peak_colour: Rgb,
        sensitivity: f64,
        decay: f64,
    },
}

impl Base {
    /// `params` has been through merge(), so everything is there and valid
    pub fn build(mode: &str, params: &Params) -> Base {
        let float = |name: &str| params[name].as_f64().unwrap();
        let one = |name: &str| colour(&params[name]).unwrap();
        let many = |name: &str| -> Vec<Rgb> {
            params[name]
                .as_array()
                .unwrap()
                .iter()
                .map(|c| colour(c).unwrap())
                .collect()
        };
        let direction = || match params["direction"].as_str().unwrap() {
            "left" => Direction::Left,
            "outward" => Direction::Outward,
            "inward" => Direction::Inward,
            "bounce" => Direction::Bounce,
            _ => Direction::Right,
        };
        match mode {
            "off" => Base::Off,
            "static" => Base::Static(many("colours")),
            "rainbow" => Base::Rainbow {
                speed: float("speed"),
                spread: float("spread"),
                saturation: float("saturation"),
                direction: direction(),
            },
            "wave" => Base::Wave {
                colours: many("colours"),
                background: one("background"),
                speed: float("speed"),
                width: float("width"),
                direction: direction(),
            },
            "breathe" => Base::Breathe {
                colours: many("colours"),
                period: float("period"),
                low: float("low"),
            },
            "sound" => Base::Sound {
                style: match params["style"].as_str().unwrap() {
                    "pulse" => SoundStyle::Pulse,
                    "centre" => SoundStyle::Centre,
                    "bands" => SoundStyle::Bands,
                    _ => SoundStyle::Meter,
                },
                colour: one("colour"),
                peak_colour: one("peak_colour"),
                sensitivity: float("sensitivity"),
                decay: float("decay"),
            },
            _ => Base::Auto,
        }
    }

    /// whether the picture changes with time alone. sound only moves while
    /// there's something to hear, the bar loop looks at the levels for that.
    pub fn moves(&self) -> bool {
        matches!(
            self,
            Base::Rainbow { .. } | Base::Wave { .. } | Base::Breathe { .. }
        )
    }

    /// the colours `t` seconds after the mode started. auto draws black:
    /// that's only shown when an overlay has borrowed the bar from the firmware.
    pub fn render(&self, t: f64, levels: &Levels, segments: usize) -> Vec<Rgb> {
        let n = segments;
        match self {
            Base::Auto | Base::Off => vec![Rgb::BLACK; n],
            Base::Static(colours) => (0..n)
                .map(|i| colours.get(i).copied().unwrap_or(Rgb::BLACK))
                .collect(),
            Base::Rainbow {
                speed,
                spread,
                saturation,
                direction,
            } => {
                let step = spread / n as f64;
                let sign = if *direction == Direction::Left {
                    1.0
                } else {
                    -1.0
                };
                (0..n)
                    .map(|i| hsv(t * speed + sign * step * i as f64, *saturation))
                    .collect()
            }
            Base::Wave {
                colours,
                background,
                speed,
                width,
                direction,
            } => {
                let pass = (t * speed).floor();
                let mut progress = t * speed - pass;
                if *direction == Direction::Bounce && pass as u64 % 2 == 1 {
                    progress = 1.0 - progress;
                }
                let colour = colours[pass as usize % colours.len()];
                bump(*direction, progress, *width, n)
                    .into_iter()
                    .map(|strength| mix(*background, colour, strength))
                    .collect()
            }
            Base::Breathe {
                colours,
                period,
                low,
            } => {
                let breath = (t / period).floor();
                let swell = 0.5 * (1.0 - (2.0 * PI * t / period).cos());
                let colour = colours[breath as usize % colours.len()];
                vec![mix(Rgb::BLACK, colour, low + (1.0 - low) * swell); n]
            }
            Base::Sound {
                style,
                colour,
                peak_colour,
                sensitivity,
                ..
            } => {
                let loud = |level: f64| (level * sensitivity).clamp(0.0, 1.0);
                let across = |i: usize| {
                    if n > 1 {
                        i as f64 / (n - 1) as f64
                    } else {
                        0.0
                    }
                };
                let level = loud(levels.overall);
                match style {
                    SoundStyle::Pulse => {
                        vec![mix(Rgb::BLACK, mix(*colour, *peak_colour, level), level); n]
                    }
                    SoundStyle::Meter => (0..n)
                        .map(|i| {
                            let lit = (level * n as f64 - i as f64).clamp(0.0, 1.0);
                            mix(Rgb::BLACK, mix(*colour, *peak_colour, across(i)), lit)
                        })
                        .collect(),
                    SoundStyle::Centre => {
                        let (places, far) = positions(Direction::Outward, n);
                        places
                            .into_iter()
                            .map(|place| {
                                let lit = (level * (far + 1.0) - place).clamp(0.0, 1.0);
                                let tint = if far > 0.0 { place / far } else { 0.0 };
                                mix(Rgb::BLACK, mix(*colour, *peak_colour, tint), lit)
                            })
                            .collect()
                    }
                    SoundStyle::Bands => (0..n)
                        .map(|i| {
                            let band = loud(levels.bands[i * levels.bands.len() / n.max(1)]);
                            mix(Rgb::BLACK, mix(*colour, *peak_colour, across(i)), band)
                        })
                        .collect(),
                }
            }
        }
    }
}

/// where each segment sits along the direction of travel, and the furthest place
fn positions(direction: Direction, n: usize) -> (Vec<f64>, f64) {
    let last = n.saturating_sub(1) as f64;
    let from_middle = |i: usize| (i as f64 - last / 2.0).abs().floor();
    let far = match direction {
        Direction::Outward | Direction::Inward => from_middle(0),
        _ => last,
    };
    let places = (0..n).map(|i| match direction {
        Direction::Right | Direction::Bounce => i as f64,
        Direction::Left => last - i as f64,
        Direction::Outward => from_middle(i),
        Direction::Inward => far - from_middle(i),
    });
    (places.collect(), far)
}

/// one soft-edged blob crossing the bar: how strongly it lights each segment
/// when it's `progress` (0 to 1) of the way through. it starts and ends just
/// off the ends, so a pass fades in and out instead of popping.
pub fn bump(direction: Direction, progress: f64, width: f64, n: usize) -> Vec<f64> {
    let (places, far) = positions(direction, n);
    let centre = -width / 2.0 + progress * (far + width);
    places
        .into_iter()
        .map(|place| {
            let distance = (place - centre).abs();
            if distance >= width / 2.0 {
                0.0
            } else {
                0.5 * (1.0 + (2.0 * PI * distance / width).cos())
            }
        })
        .collect()
}

pub fn mix(from: Rgb, to: Rgb, amount: f64) -> Rgb {
    let amount = amount.clamp(0.0, 1.0);
    let channel = |a: u8, b: u8| (a as f64 + (b as f64 - a as f64) * amount).round() as u8;
    Rgb(
        channel(from.0, to.0),
        channel(from.1, to.1),
        channel(from.2, to.2),
    )
}

/// full brightness colour at `hue` turns round the wheel
fn hsv(hue: f64, saturation: f64) -> Rgb {
    let sector = hue.rem_euclid(1.0) * 6.0;
    let rise = sector.fract();
    let (r, g, b) = match sector as u32 {
        0 => (1.0, rise, 0.0),
        1 => (1.0 - rise, 1.0, 0.0),
        2 => (0.0, 1.0, rise),
        3 => (0.0, 1.0 - rise, 1.0),
        4 => (rise, 0.0, 1.0),
        _ => (1.0, 0.0, 1.0 - rise),
    };
    let channel = |c: f64| ((1.0 - saturation + saturation * c) * 255.0).round() as u8;
    Rgb(channel(r), channel(g), channel(b))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn built(mode: &str, changes: Value) -> Base {
        let spec = spec(mode).unwrap();
        let params = merge(spec, None, changes.as_object().unwrap()).unwrap();
        Base::build(mode, &params)
    }

    const QUIET: Levels = Levels {
        overall: 0.0,
        bands: [0.0; 4],
    };

    #[test]
    fn every_default_is_valid() {
        for mode in MODES {
            let params = merge(mode, None, &Params::new()).unwrap();
            for param in mode.params {
                check(param, &params[param.name]).unwrap();
            }
            Base::build(mode.name, &params).render(1.3, &QUIET, 4);
        }
    }

    #[test]
    fn merge_keeps_saved_and_rejects_nonsense() {
        let wave = spec("wave").unwrap();
        let saved = merge(wave, None, json!({"speed": 3.0}).as_object().unwrap()).unwrap();
        let next = merge(wave, Some(&saved), json!({"width": 1}).as_object().unwrap()).unwrap();
        assert_eq!(next["speed"], json!(3.0));
        assert_eq!(next["width"], json!(1));
        assert_eq!(next["direction"], json!("right"));

        let bad = |changes: Value| merge(wave, None, changes.as_object().unwrap()).unwrap_err();
        assert_eq!(
            bad(json!({"speed": 50})),
            "speed is a number from 0.1 to 10"
        );
        assert_eq!(
            bad(json!({"speed": "fast"})),
            "speed is a number from 0.1 to 10"
        );
        assert_eq!(bad(json!({"colours": []})), "colours takes 1 to 8 colours");
        assert!(bad(json!({"colours": ["red"]})).contains("#rrggbb"));
        assert!(bad(json!({"direction": "up"})).starts_with("direction is one of right"));
        assert_eq!(
            bad(json!({"wobble": 1})),
            "the wave mode has no setting called wobble"
        );

        let fixed = spec("static").unwrap();
        let three = json!({"colours": ["#000000", "#000000", "#000000"]});
        assert_eq!(
            merge(fixed, None, three.as_object().unwrap()).unwrap_err(),
            "colours takes 4 colours"
        );
    }

    #[test]
    fn a_stale_saved_value_falls_back_to_the_default() {
        let wave = spec("wave").unwrap();
        let saved = json!({"speed": 999, "width": 3.0});
        let merged = merge(wave, saved.as_object(), &Params::new()).unwrap();
        assert_eq!(merged["speed"], json!(1.0));
        assert_eq!(merged["width"], json!(3.0));
    }

    #[test]
    fn params_text() {
        assert!(parse_params("").unwrap().is_empty());
        assert_eq!(parse_params(r#"{"speed":2}"#).unwrap()["speed"], json!(2));
        assert!(parse_params("[1]").is_err());
        assert!(parse_params("speed=2").is_err());
    }

    #[test]
    fn description_lists_every_mode() {
        let described = describe();
        let names: Vec<_> = described
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["name"].clone())
            .collect();
        assert_eq!(
            names,
            ["auto", "off", "static", "rainbow", "wave", "breathe", "sound"]
        );
        let wave = &described[4];
        assert_eq!(
            wave["params"][2],
            json!({"name": "speed", "label": "Speed", "type": "float",
            "min": 0.1, "max": 10.0, "default": 1.0})
        );
        assert_eq!(wave["params"][4]["options"][4], json!("bounce"));
    }

    #[test]
    fn mixing() {
        assert_eq!(mix(Rgb(0, 0, 0), Rgb(255, 100, 0), 0.5), Rgb(128, 50, 0));
        assert_eq!(
            mix(Rgb(10, 20, 30), Rgb(255, 255, 255), 0.0),
            Rgb(10, 20, 30)
        );
        assert_eq!(
            mix(Rgb(10, 20, 30), Rgb(255, 255, 255), 7.0),
            Rgb(255, 255, 255)
        );
    }

    #[test]
    fn hue_wheel() {
        assert_eq!(hsv(0.0, 1.0), Rgb(255, 0, 0));
        assert_eq!(hsv(1.0 / 3.0, 1.0), Rgb(0, 255, 0));
        assert_eq!(hsv(2.0 / 3.0, 1.0), Rgb(0, 0, 255));
        assert_eq!(hsv(-1.0 / 3.0, 1.0), Rgb(0, 0, 255));
        assert_eq!(hsv(0.5, 0.0), Rgb(255, 255, 255));
    }

    #[test]
    fn static_and_off() {
        let colours = json!({"colours": ["#010101", "#020202", "#030303", "#040404"]});
        let frame = built("static", colours).render(9.0, &QUIET, 4);
        assert_eq!(
            frame,
            [Rgb(1, 1, 1), Rgb(2, 2, 2), Rgb(3, 3, 3), Rgb(4, 4, 4)]
        );
        assert_eq!(
            built("off", json!({})).render(0.0, &QUIET, 4),
            [Rgb::BLACK; 4]
        );
        assert!(!built("off", json!({})).moves());
        assert!(built("rainbow", json!({})).moves());
        assert!(!built("sound", json!({})).moves());
    }

    #[test]
    fn rainbow_with_no_spread_is_one_colour() {
        let frame = built("rainbow", json!({"spread": 0.0, "speed": 1.0})).render(0.5, &QUIET, 4);
        assert_eq!(frame, [Rgb(0, 255, 255); 4]);
        let spread = built("rainbow", json!({"spread": 1.0})).render(0.0, &QUIET, 4);
        assert_eq!(spread[0], Rgb(255, 0, 0));
        assert_ne!(spread[0], spread[1]);
    }

    #[test]
    fn bump_travels_the_right_way() {
        // off the bar at both ends of a pass
        assert_eq!(bump(Direction::Right, 0.0, 2.0, 4), [0.0; 4]);
        assert_eq!(bump(Direction::Right, 1.0, 2.0, 4), [0.0; 4]);
        // a fifth of the way puts the middle of a width 2 blob on segment 0
        let early = bump(Direction::Right, 0.2, 2.0, 4);
        assert!((early[0] - 1.0).abs() < 1e-9 && early[3] == 0.0);
        let late = bump(Direction::Left, 0.2, 2.0, 4);
        assert!((late[3] - 1.0).abs() < 1e-9 && late[0] == 0.0);
        let out = bump(Direction::Outward, 1.0 / 3.0, 2.0, 4);
        assert!(out[1] == out[2] && out[0] == out[3] && out[1] > out[0]);
        let inward = bump(Direction::Inward, 1.0 / 3.0, 2.0, 4);
        assert!(inward[0] == inward[3] && inward[0] > inward[1]);
    }

    #[test]
    fn wave_takes_the_next_colour_each_pass() {
        let wave = built("wave", json!({"speed": 1.0, "width": 2.0}));
        assert_eq!(wave.render(0.2, &QUIET, 4)[0], Rgb(255, 0, 0));
        assert_eq!(wave.render(1.2, &QUIET, 4)[0], Rgb(0, 0, 255));
        assert_eq!(wave.render(2.2, &QUIET, 4)[0], Rgb(255, 0, 0));
        let bounce = built("wave", json!({"direction": "bounce"}));
        // the second pass comes back from the far end
        assert_eq!(bounce.render(1.2, &QUIET, 4)[3], Rgb(0, 0, 255));
        assert_eq!(bounce.render(1.8, &QUIET, 4)[0], Rgb(0, 0, 255));
    }

    #[test]
    fn breathe_swells_and_dips() {
        let breathe = built(
            "breathe",
            json!({"period": 4.0, "colours": ["#ff0000", "#00ff00"]}),
        );
        assert_eq!(breathe.render(0.0, &QUIET, 4), [Rgb::BLACK; 4]);
        assert_eq!(breathe.render(2.0, &QUIET, 4), [Rgb(255, 0, 0); 4]);
        assert_eq!(breathe.render(6.0, &QUIET, 4), [Rgb(0, 255, 0); 4]);
        let floor = built("breathe", json!({"low": 0.5}));
        assert_eq!(floor.render(0.0, &QUIET, 4), [Rgb(128, 128, 128); 4]);
    }

    #[test]
    fn sound_styles() {
        let half = Levels {
            overall: 0.5,
            bands: [1.0, 0.0, 0.5, 0.0],
        };
        let colours = json!({"colour": "#00ff00", "peak_colour": "#00ff00"});
        let with = |style: &str| {
            let mut changes = colours.clone();
            changes["style"] = json!(style);
            built("sound", changes).render(0.0, &half, 4)
        };
        let green = Rgb(0, 255, 0);
        assert_eq!(with("meter"), [green, green, Rgb::BLACK, Rgb::BLACK]);
        assert_eq!(with("centre"), [Rgb::BLACK, green, green, Rgb::BLACK]);
        assert_eq!(with("pulse"), [Rgb(0, 128, 0); 4]);
        assert_eq!(
            with("bands"),
            [green, Rgb::BLACK, Rgb(0, 128, 0), Rgb::BLACK]
        );
        assert_eq!(
            built("sound", json!({})).render(0.0, &QUIET, 4),
            [Rgb::BLACK; 4]
        );

        let keen = built(
            "sound",
            json!({"sensitivity": 2.0, "style": "pulse", "colour": "#ffffff",
            "peak_colour": "#ffffff"}),
        );
        assert_eq!(keen.render(0.0, &half, 4), [Rgb(255, 255, 255); 4]);
    }
}
