use gpui_kit::component::alert::Alert;
use gpui_kit::component::button::{Toggle, ToggleGroup, ToggleVariants};
use gpui_kit::component::select::Select;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{ActiveTheme, Sizable, StyledExt, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{App, Context, Div, SharedString, Window, div, px};
use serde_json::Value;

use crate::app::{Alloy, Link};
use crate::daemon::{self, Failure};
use crate::model::sentence;
use crate::ui::{self, Choice};

/// the desktop's power profiles, in the order its own switch shows them
const POWER_PROFILES: &[&str] = &["power-saver", "balanced", "performance"];

/// more profiles than this and the segmented switch gets too wide, so it becomes a dropdown
const MOST_SEGMENTS: usize = 4;

pub fn down_text(failure: &Failure) -> String {
    match failure {
        Failure::NotRunning => "alloyd isn't running, so settings can't be read or changed. \
            Start it with: sudo systemctl start alloyd"
            .into(),
        other => other.to_string(),
    }
}

fn tile(label: &'static str, value: String, detail: String, cx: &App) -> Div {
    ui::card(cx)
        .gap_1()
        .child(ui::muted(label, cx).text_xs())
        .child(div().text_xl().font_semibold().child(value))
        // always there, even when empty, so a detail showing up doesn't move the grid
        .child(ui::muted(detail, cx).text_xs().h(px(16.)).truncate())
}

fn degrees(value: Option<f64>) -> String {
    value.map_or("Unknown".into(), |value| format!("{value:.1} °C"))
}

impl Alloy {
    /// keeps the dropdowns on this page in step with the daemon's profile list and mapping
    pub(crate) fn sync_overview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(haptics) = self.props.haptics {
            self.haptics.update(cx, |slider, cx| {
                if slider.value().end().round() as u8 != haptics {
                    slider.set_value(haptics as f32, window, cx);
                }
            });
        }

        // rebuilding closes a dropdown that's open, so only do it when something changed
        let from = Some((
            self.props.thermal_profiles.clone(),
            self.props.thermal_profile.clone(),
            self.props.power_profile_map.clone(),
        ));
        if self.map_built_from == from {
            return;
        }
        self.map_built_from = from;
        let choices: Vec<Choice> = self
            .props
            .thermal_profiles
            .iter()
            .map(|name| Choice::new(name, sentence(name)))
            .collect();
        self.map_rows.clear();
        self.map_subscriptions.clear();
        self.profile_dropdown = None;

        if choices.len() > MOST_SEGMENTS {
            let dropdown = ui::dropdown(choices.clone(), &self.props.thermal_profile, window, cx);
            self.map_subscriptions
                .push(ui::on_pick(&dropdown, window, cx, |this, name, _, cx| {
                    this.set_profile(name, cx)
                }));
            self.profile_dropdown = Some(dropdown);
        }

        let Some(map) = self.props.power_profile_map.clone() else {
            return;
        };
        let known = POWER_PROFILES.iter().map(|power| power.to_string());
        let extra = map
            .iter()
            .map(|(power, _)| power.clone())
            .filter(|power| !POWER_PROFILES.contains(&power.as_str()));
        for power in known.chain(extra) {
            let thermal = map
                .iter()
                .find(|(of, _)| *of == power)
                .map_or("", |(_, thermal)| thermal.as_str());
            let dropdown = ui::dropdown(choices.clone(), thermal, window, cx);
            let key = power.clone();
            self.map_subscriptions.push(ui::on_pick(
                &dropdown,
                window,
                cx,
                move |this, thermal, _, cx| this.set_mapping(key.clone(), thermal, cx),
            ));
            self.map_rows.push((power, dropdown));
        }
    }

    fn done(&mut self, error: Option<String>, cx: &mut Context<Self>) {
        self.error = error;
        cx.notify();
    }

    fn set_profile(&mut self, name: String, cx: &mut Context<Self>) {
        daemon::call(
            self.daemon.as_ref(),
            cx,
            async move |proxy| proxy.set_thermal_profile(&name).await,
            Self::done,
        );
    }

    pub(crate) fn set_haptics(&mut self, strength: u8, cx: &mut Context<Self>) {
        daemon::call(
            self.daemon.as_ref(),
            cx,
            async move |proxy| proxy.set_touchpad_haptics(strength).await,
            |this, error, cx| {
                this.haptics_error = error;
                cx.notify();
            },
        );
    }

    fn set_mapping(&mut self, power: String, thermal: String, cx: &mut Context<Self>) {
        let mut map = serde_json::Map::new();
        for (of, to) in self.props.power_profile_map.iter().flatten() {
            map.insert(of.clone(), Value::String(to.clone()));
        }
        map.insert(power, Value::String(thermal));
        let json = Value::Object(map).to_string();
        daemon::call(
            self.daemon.as_ref(),
            cx,
            async move |proxy| proxy.set_power_profile_map(&json).await,
            Self::done,
        );
    }

    fn profile_card(&mut self, cx: &mut Context<Self>) -> Div {
        let current = self.props.thermal_profile.clone();
        let names = self.props.thermal_profiles.clone();
        let power = self
            .status
            .as_ref()
            .and_then(|status| status.power_profile.as_deref())
            .map(sentence);
        let follow_about: Option<SharedString> =
            power.map(|power| format!("Desktop power profile now: {power}").into());

        let picker = match &self.profile_dropdown {
            Some(dropdown) => Select::new(dropdown)
                .accessibility_label("Thermal profile")
                .w(px(220.))
                .into_any_element(),
            None => ToggleGroup::new("thermal-profile")
                .segmented()
                .single()
                .outline()
                .accessibility_label("Thermal profile")
                .children(names.iter().enumerate().map(|(index, name)| {
                    Toggle::new(index)
                        .label(sentence(name))
                        .checked(*name == current)
                }))
                .on_click(cx.listener(move |this, checked: &Vec<bool>, _, cx| {
                    // clicking the profile that's already on unchecks it in the group.
                    // there's always one profile, so just draw it checked again
                    match checked.iter().position(|on| *on) {
                        Some(index) => this.set_profile(names[index].clone(), cx),
                        None => cx.notify(),
                    }
                }))
                .into_any_element(),
        };

        ui::card(cx)
            .child(ui::row("Thermal profile", None, picker, cx))
            .child(ui::row(
                "Follow the desktop power profile",
                follow_about,
                Switch::new("follow")
                    .checked(self.props.follow_power_profile)
                    .accessibility_label("Follow the desktop power profile")
                    .on_click(cx.listener(|this, follow: &bool, _, cx| {
                        let follow = *follow;
                        daemon::call(
                            this.daemon.as_ref(),
                            cx,
                            async move |proxy| proxy.set_follow_power_profile(follow).await,
                            Self::done,
                        );
                    })),
                cx,
            ))
            .when(!self.map_rows.is_empty(), |card| {
                card.child(
                    v_flex()
                        .gap_2()
                        .pl_4()
                        .border_l_2()
                        .border_color(cx.theme().border)
                        .children(self.map_rows.iter().map(|(power, dropdown)| {
                            ui::row(
                                sentence(power),
                                None,
                                Select::new(dropdown)
                                    .small()
                                    .accessibility_label(format!(
                                        "Thermal profile for {}",
                                        sentence(power)
                                    ))
                                    .w(px(180.)),
                                cx,
                            )
                        })),
                )
            })
            .children(ui::problem(&self.error, cx))
    }

    fn trackpad_card(&self, cx: &App) -> Div {
        let strength = self.haptics.read(cx).value().end();
        ui::card(cx)
            .child(ui::row(
                "Trackpad haptic strength",
                None,
                ui::number(
                    "Trackpad haptic strength",
                    &self.haptics,
                    format!("{strength:.0}%"),
                    cx,
                ),
                cx,
            ))
            .children(ui::problem(&self.haptics_error, cx))
    }

    pub(crate) fn overview(&mut self, _: &mut Window, cx: &mut Context<Self>) -> Div {
        let page = ui::page("Overview");
        let page = match &self.link {
            Link::Down(failure) => {
                return page.child(Alert::error("down", down_text(failure)));
            }
            Link::Connecting => return page,
            Link::Up => page,
        };

        let status = self.status.clone().unwrap_or_default();
        let thermal = status.thermal.clone().unwrap_or_default();
        let temp = |name: &str| thermal.temps.get(name).and_then(Value::as_f64);

        let fans = if status.fans_rpm.is_empty() {
            "Unknown".to_string()
        } else {
            let speeds: Vec<String> = status.fans_rpm.iter().map(i64::to_string).collect();
            format!("{} rpm", speeds.join(" · "))
        };
        let fan_floor = thermal
            .fan_duty
            .filter(|duty| *duty > 0.0)
            .map_or(String::new(), |duty| {
                format!("Minimum {:.0}%", duty / 255.0 * 100.0)
            });

        let battery = status.battery.clone().unwrap_or_default();
        let charge = battery
            .percent
            .map_or("Unknown".into(), |percent| format!("{percent:.0}%"));
        let mut battery_detail = battery.status.as_deref().map(sentence).unwrap_or_default();
        if let Some(watts) = battery.watts {
            if !battery_detail.is_empty() {
                battery_detail.push_str(" · ");
            }
            battery_detail.push_str(&format!("{:.1} W", watts.abs()));
        }

        let (speakers, speaker_detail) = match &status.speakers {
            Some(speakers) => {
                let mut detail = match speakers.gain.as_str() {
                    "" => String::new(),
                    gain => format!("Level: {gain}"),
                };
                if !speakers.detail.is_empty() {
                    detail = format!("{detail} · {}", speakers.detail);
                }
                (sentence(&speakers.state), detail)
            }
            None => ("Unknown".into(), "No state reported".into()),
        };

        let limit = |value: Option<f64>, scale: f64, digits: usize, unit: &str| match value {
            Some(value) if value > 0.0 => format!("{:.digits$} {unit}", value / scale),
            _ => "None".to_string(),
        };
        let limit_detail = if status.thermal.is_none() {
            "The thermal service isn't running"
        } else {
            ""
        };

        // only on a machine whose pad has the setting
        let trackpad = self.props.haptics.map(|_| self.trackpad_card(cx));
        page.child(self.profile_card(cx)).children(trackpad).child(
            div()
                .grid()
                .grid_cols(3)
                .gap_3()
                .child(tile(
                    "Hottest CPU core",
                    degrees(temp("cpu_hottest")),
                    String::new(),
                    cx,
                ))
                .child(tile("Skin", degrees(temp("skin")), String::new(), cx))
                .child(tile("Fans", fans, fan_floor, cx))
                .child(tile(
                    "CPU limit",
                    limit(thermal.cpu_max_khz, 1e6, 2, "GHz"),
                    limit_detail.into(),
                    cx,
                ))
                .child(tile(
                    "GPU limit",
                    limit(thermal.gpu_max_hz, 1e6, 0, "MHz"),
                    limit_detail.into(),
                    cx,
                ))
                .child(tile("Battery", charge, battery_detail, cx))
                .child(tile("Speaker protection", speakers, speaker_detail, cx)),
        )
    }
}
