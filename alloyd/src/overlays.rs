//! what's drawn over the base mode: lights for waiting notifications and a
//! short reaction when one arrives.

use std::f64::consts::PI;

use alloy_common::Rgb;
use serde::{Deserialize, Serialize};

use crate::modes::{bump, mix, Direction};

const MAX_RULES: usize = 16;
const PULSE_SECONDS: f64 = 2.5;

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Default)]
#[serde(rename_all = "lowercase")]
pub enum Urgency {
    #[default]
    Low,
    Normal,
    Critical,
}

impl Urgency {
    /// from the notification spec's urgency hint
    pub fn from_hint(hint: u32) -> Urgency {
        match hint {
            0 => Urgency::Low,
            1 => Urgency::Normal,
            _ => Urgency::Critical,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug, Default)]
#[serde(rename_all = "lowercase")]
pub enum UrgencyMatch {
    #[default]
    Any,
    Low,
    Normal,
    Critical,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(default, deny_unknown_fields)]
pub struct Rule {
    /// the sending app's name, any case. empty matches every app
    pub app: String,
    pub urgency: UrgencyMatch,
    /// -1 lights the whole bar
    pub segment: i32,
    pub colour: Rgb,
    pub pulse: bool,
}

impl Default for Rule {
    fn default() -> Rule {
        Rule {
            app: String::new(),
            urgency: UrgencyMatch::Any,
            segment: 3,
            colour: Rgb(0, 160, 255),
            pulse: false,
        }
    }
}

impl Rule {
    fn matches(&self, pending: &Pending) -> bool {
        let urgency = match self.urgency {
            UrgencyMatch::Any => true,
            UrgencyMatch::Low => pending.urgency == Urgency::Low,
            UrgencyMatch::Normal => pending.urgency == Urgency::Normal,
            UrgencyMatch::Critical => pending.urgency == Urgency::Critical,
        };
        urgency && (self.app.is_empty() || self.app.eq_ignore_ascii_case(&pending.app))
    }
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(default, deny_unknown_fields)]
pub struct Indicators {
    pub enabled: bool,
    /// whether a notification whose popup timed out still counts as waiting
    pub keep_expired: bool,
    /// forget a waiting notification after this long, 0 for never
    pub max_age_minutes: u32,
    /// the first rule that matches a notification decides its light
    pub rules: Vec<Rule>,
}

impl Default for Indicators {
    fn default() -> Indicators {
        Indicators {
            enabled: false,
            keep_expired: true,
            max_age_minutes: 60,
            rules: vec![Rule::default()],
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum ReactionStyle {
    Flash,
    Sweep,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(default, deny_unknown_fields)]
pub struct Reactions {
    pub enabled: bool,
    pub style: ReactionStyle,
    pub colour: Rgb,
    /// seconds
    pub duration: f64,
    pub min_urgency: Urgency,
}

impl Default for Reactions {
    fn default() -> Reactions {
        Reactions {
            enabled: false,
            style: ReactionStyle::Sweep,
            colour: Rgb(255, 255, 255),
            duration: 0.8,
            min_urgency: Urgency::Low,
        }
    }
}

impl Indicators {
    pub fn check(&self, segments: usize) -> Result<(), String> {
        if self.max_age_minutes > 1440 {
            return Err("max_age_minutes goes from 0 to 1440".to_string());
        }
        if self.rules.len() > MAX_RULES {
            return Err(format!("there's room for {MAX_RULES} indicator rules"));
        }
        if self
            .rules
            .iter()
            .any(|rule| rule.segment < -1 || rule.segment >= segments as i32)
        {
            let last = segments.saturating_sub(1);
            return Err(format!(
                "a rule's segment is 0 to {last}, or -1 for the whole bar"
            ));
        }
        Ok(())
    }

    /// paints the lights for what's waiting. says whether anything was lit
    /// and whether any of it pulses, which needs the frame timer.
    pub fn paint(&self, waiting: &[&Pending], t: f64, frame: &mut [Rgb]) -> (bool, bool) {
        let (mut lit, mut pulsing) = (false, false);
        if !self.enabled {
            return (lit, pulsing);
        }
        // backwards, so that an earlier rule ends up on top of a later one
        for (index, rule) in self.rules.iter().enumerate().rev() {
            let first_match = |pending: &&Pending| {
                self.rules
                    .iter()
                    .position(|candidate| candidate.matches(pending))
                    == Some(index)
            };
            if !waiting.iter().any(first_match) {
                continue;
            }
            let level = if rule.pulse {
                0.6 + 0.4 * (2.0 * PI * t / PULSE_SECONDS).cos()
            } else {
                1.0
            };
            let colour = mix(Rgb::BLACK, rule.colour, level);
            match usize::try_from(rule.segment) {
                Ok(segment) => {
                    if let Some(slot) = frame.get_mut(segment) {
                        *slot = colour;
                    }
                }
                Err(_) => frame.fill(colour),
            }
            lit = true;
            pulsing |= rule.pulse;
        }
        (lit, pulsing)
    }

    pub fn counts(&self, pending: &Pending) -> bool {
        self.keep_expired || !pending.expired
    }
}

impl Reactions {
    pub fn check(&self) -> Result<(), String> {
        if !(0.2..=5.0).contains(&self.duration) {
            return Err("a reaction's duration goes from 0.2 to 5 seconds".to_string());
        }
        Ok(())
    }

    pub fn wanted_for(&self, urgency: Urgency) -> bool {
        self.enabled && urgency >= self.min_urgency
    }

    /// `progress` runs from 0 to 1 over the reaction
    pub fn paint(&self, progress: f64, frame: &mut [Rgb]) {
        match self.style {
            ReactionStyle::Flash => {
                let fade = (1.0 - progress).clamp(0.0, 1.0).powi(2);
                for slot in frame.iter_mut() {
                    *slot = mix(*slot, self.colour, fade);
                }
            }
            ReactionStyle::Sweep => {
                let strengths = bump(Direction::Right, progress, 2.5, frame.len());
                for (slot, strength) in frame.iter_mut().zip(strengths) {
                    *slot = mix(*slot, self.colour, strength);
                }
            }
        }
    }
}

/// a notification the agent says hasn't been dealt with
#[derive(Deserialize, Clone, PartialEq, Debug)]
pub struct Pending {
    pub id: u32,
    #[serde(default)]
    pub app: String,
    #[serde(default, deserialize_with = "urgency_hint")]
    pub urgency: Urgency,
    #[serde(default)]
    pub expired: bool,
}

fn urgency_hint<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Urgency, D::Error> {
    u32::deserialize(deserializer).map(Urgency::from_hint)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pending(app: &str, urgency: Urgency) -> Pending {
        Pending {
            id: 1,
            app: app.to_string(),
            urgency,
            expired: false,
        }
    }

    fn rule(app: &str, urgency: UrgencyMatch, segment: i32, colour: Rgb) -> Rule {
        Rule {
            app: app.to_string(),
            urgency,
            segment,
            colour,
            pulse: false,
        }
    }

    const RED: Rgb = Rgb(255, 0, 0);
    const GREEN: Rgb = Rgb(0, 255, 0);
    const BLUE: Rgb = Rgb(0, 0, 255);

    #[test]
    fn first_matching_rule_lights_its_segment() {
        let indicators = Indicators {
            enabled: true,
            rules: vec![
                rule("Konsole", UrgencyMatch::Any, 0, RED),
                rule("", UrgencyMatch::Critical, -1, GREEN),
                rule("", UrgencyMatch::Any, 3, BLUE),
            ],
            ..Default::default()
        };
        let paint = |waiting: &[&Pending]| {
            let mut frame = [Rgb::BLACK; 4];
            let result = indicators.paint(waiting, 0.0, &mut frame);
            (frame, result)
        };
        assert_eq!(paint(&[]), ([Rgb::BLACK; 4], (false, false)));
        let konsole = pending("konsole", Urgency::Normal);
        assert_eq!(
            paint(&[&konsole]).0,
            [RED, Rgb::BLACK, Rgb::BLACK, Rgb::BLACK]
        );
        let mail = pending("Mail", Urgency::Low);
        assert_eq!(
            paint(&[&mail, &konsole]).0,
            [RED, Rgb::BLACK, Rgb::BLACK, BLUE]
        );
        let alarm = pending("Battery", Urgency::Critical);
        assert_eq!(paint(&[&alarm, &konsole]).0, [RED, GREEN, GREEN, GREEN]);
    }

    #[test]
    fn disabled_indicators_paint_nothing() {
        let indicators = Indicators::default();
        let mut frame = [RED; 4];
        let one = pending("x", Urgency::Normal);
        assert_eq!(indicators.paint(&[&one], 0.0, &mut frame), (false, false));
        assert_eq!(frame, [RED; 4]);
    }

    #[test]
    fn pulsing_dims_and_asks_for_frames() {
        let mut only = Rule {
            pulse: true,
            colour: Rgb(200, 0, 0),
            ..Default::default()
        };
        only.segment = 1;
        let indicators = Indicators {
            enabled: true,
            rules: vec![only],
            ..Default::default()
        };
        let one = pending("x", Urgency::Normal);
        let mut frame = [Rgb::BLACK; 4];
        assert_eq!(indicators.paint(&[&one], 0.0, &mut frame), (true, true));
        assert_eq!(frame[1], Rgb(200, 0, 0));
        indicators.paint(&[&one], PULSE_SECONDS / 2.0, &mut frame);
        assert_eq!(frame[1], Rgb(40, 0, 0));
    }

    #[test]
    fn settings_are_checked() {
        let mut indicators = Indicators::default();
        indicators.check(4).unwrap();
        indicators.rules[0].segment = 4;
        assert!(indicators.check(4).unwrap_err().contains("0 to 3"));
        let reactions = Reactions {
            duration: 30.0,
            ..Default::default()
        };
        assert!(reactions.check().is_err());
        assert!(serde_json::from_str::<Reactions>(r#"{"sparkle":true}"#).is_err());
        let parsed: Indicators = serde_json::from_str(
            r##"{"enabled":true,"rules":[{"app":"Mail","colour":"#ff0000"}]}"##,
        )
        .unwrap();
        assert_eq!(parsed.rules[0].colour, RED);
        assert_eq!(parsed.rules[0].segment, 3);
        assert!(parsed.keep_expired);
    }

    #[test]
    fn reactions() {
        let flash = Reactions {
            style: ReactionStyle::Flash,
            ..Default::default()
        };
        let mut frame = [RED; 4];
        flash.paint(0.0, &mut frame);
        assert_eq!(frame, [Rgb(255, 255, 255); 4]);
        flash.paint(1.0, &mut frame);
        assert_eq!(frame, [Rgb(255, 255, 255); 4]);
        let mut frame = [RED; 4];
        flash.paint(1.0, &mut frame);
        assert_eq!(frame, [RED; 4]);

        let sweep = Reactions::default();
        let mut early = [Rgb::BLACK; 4];
        sweep.paint(0.25, &mut early);
        let mut late = [Rgb::BLACK; 4];
        sweep.paint(0.75, &mut late);
        assert!(early[0].0 > early[3].0 && late[3].0 > late[0].0);

        let picky = Reactions {
            enabled: true,
            min_urgency: Urgency::Normal,
            ..Default::default()
        };
        assert!(!picky.wanted_for(Urgency::Low));
        assert!(picky.wanted_for(Urgency::Critical));
        assert!(!Reactions::default().wanted_for(Urgency::Critical));
    }

    #[test]
    fn pending_from_the_agent() {
        let list: Vec<Pending> =
            serde_json::from_str(r#"[{"id":7,"app":"Mail","urgency":2,"expired":true},{"id":8}]"#)
                .unwrap();
        assert_eq!(list[0].urgency, Urgency::Critical);
        assert!(list[0].expired);
        assert_eq!(list[1].urgency, Urgency::Low);
    }
}
