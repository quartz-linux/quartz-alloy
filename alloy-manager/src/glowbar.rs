//! the glow bar page. the mode list and each mode's controls are built from what alloyd
//! describes in GlowBarModes, so a new mode in the daemon shows up here without a change.

use std::time::Duration;

use alloy_common::Rgb;
use gpui_kit::assets::IconName;
use gpui_kit::component::alert::Alert;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::color_picker::ColorPickerState;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::select::Select;
use gpui_kit::component::slider::{SliderEvent, SliderState};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{ActiveTheme, Disableable, Sizable, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, Div, Entity, SharedString, Subscription, Task, Window, div, px,
};
use serde_json::{Map, Value, json};

use crate::daemon::{self, Daemon};
use crate::model::{self, Glow, Mode, Param, Props, sentence};
use crate::ui::{self, Choice, Dropdown};

/// how long alloyd keeps showing a preview if nothing follows it. long enough to cover the
/// pause before a change is saved, short enough that the bar recovers if this app dies
const PREVIEW_SECONDS: u32 = 5;

/// a change is saved once the controls have been quiet this long. dragging a colour around
/// would otherwise write alloyd's state file on every step
const SAVE_AFTER: Duration = Duration::from_millis(600);

const URGENCY_MATCHES: &[&str] = &["any", "low", "normal", "critical"];
const URGENCIES: &[&str] = &["low", "normal", "critical"];
const REACTION_STYLES: &[&str] = &["flash", "sweep"];
const AGES: &[(u64, &str)] = &[
    (0, "Never"),
    (5, "5 minutes"),
    (15, "15 minutes"),
    (30, "30 minutes"),
    (60, "1 hour"),
    (240, "4 hours"),
    (1440, "1 day"),
];

enum Control {
    Number {
        param: Param,
        slider: Entity<SliderState>,
        whole: bool,
    },
    Bool {
        param: Param,
    },
    Colour {
        param: Param,
        picker: Entity<ColorPickerState>,
    },
    Colours {
        param: Param,
        pickers: Vec<Entity<ColorPickerState>>,
    },
    Choice {
        param: Param,
        dropdown: Dropdown,
    },
    Unknown {
        param: Param,
    },
}

struct RuleControls {
    app: Entity<InputState>,
    urgency: Dropdown,
    segment: Dropdown,
    colour: Entity<ColorPickerState>,
}

struct Overlay {
    age: Dropdown,
    rules: Vec<RuleControls>,
    style: Dropdown,
    colour: Entity<ColorPickerState>,
    duration: Entity<SliderState>,
    min_urgency: Dropdown,
    _subscriptions: Vec<Subscription>,
}

pub struct GlowBar {
    daemon: Option<Daemon>,
    glow: Option<Glow>,
    brightness: Entity<SliderState>,
    mode_dropdown: Option<Dropdown>,
    values: Map<String, Value>,
    controls: Vec<Control>,
    /// values has changes alloyd hasn't been asked to save yet
    dirty: bool,
    previewing: bool,
    preview_again: bool,
    save: Option<Task<()>>,
    indicators: Map<String, Value>,
    reactions: Map<String, Value>,
    overlay: Option<Overlay>,
    overlay_dirty: bool,
    overlay_save: Option<Task<()>>,
    /// what the bar is showing, from alloyd's status. None while the firmware has it
    frame: Option<Vec<Rgb>>,
    waiting: u64,
    bar_error: Option<String>,
    error: Option<String>,
    overlay_error: Option<String>,
    control_subscriptions: Vec<Subscription>,
    _subscriptions: Vec<Subscription>,
}

fn choices(names: &[&str]) -> Vec<Choice> {
    names
        .iter()
        .map(|name| Choice::new(*name, sentence(name)))
        .collect()
}

fn text(map: &Map<String, Value>, key: &str) -> String {
    map.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn flag(map: &Map<String, Value>, key: &str) -> bool {
    map.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn map_colour(map: &Map<String, Value>, key: &str) -> Rgb {
    map.get(key).and_then(model::colour).unwrap_or_default()
}

/// three decimals is finer than any slider step, and keeps what's sent stable enough to
/// compare with what alloyd sends back
fn rounded(value: f32) -> Value {
    json!((value as f64 * 1000.0).round() / 1000.0)
}

impl GlowBar {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let brightness = cx.new(|_| {
            SliderState::new()
                .min(0.)
                .max(255.)
                .step(1.)
                .default_value(255.)
        });
        let subscription = cx.subscribe_in(
            &brightness,
            window,
            |this, _, event: &SliderEvent, _, cx| {
                // the bar follows when the thumb is let go: every call here is a saved setting
                if let SliderEvent::Release(value) = event {
                    let brightness = value.end().round() as u32;
                    daemon::call(
                        this.daemon.as_ref(),
                        cx,
                        async move |proxy| proxy.set_glow_bar_brightness(brightness).await,
                        Self::done,
                    );
                }
                cx.notify();
            },
        );
        GlowBar {
            daemon: None,
            glow: None,
            brightness,
            mode_dropdown: None,
            values: Map::new(),
            controls: Vec::new(),
            dirty: false,
            previewing: false,
            preview_again: false,
            save: None,
            indicators: Map::new(),
            reactions: Map::new(),
            overlay: None,
            overlay_dirty: false,
            overlay_save: None,
            frame: None,
            waiting: 0,
            bar_error: None,
            error: None,
            overlay_error: None,
            control_subscriptions: Vec::new(),
            _subscriptions: vec![subscription],
        }
    }

    fn done(&mut self, error: Option<String>, cx: &mut Context<Self>) {
        self.error = error;
        cx.notify();
    }

    fn mode(&self) -> Option<&Mode> {
        let glow = self.glow.as_ref()?;
        glow.modes.iter().find(|mode| mode.name == glow.mode)
    }

    pub fn set_status(&mut self, bar: &Value, cx: &mut Context<Self>) {
        let frame = bar.get("colours").and_then(Value::as_array).map(|frame| {
            frame
                .iter()
                .map(|colour| {
                    let part =
                        |index: usize| colour.get(index).and_then(Value::as_u64).unwrap_or(0) as u8;
                    Rgb(part(0), part(1), part(2))
                })
                .collect()
        });
        let waiting = bar
            .get("pending_notifications")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let bar_error = bar
            .get("error")
            .and_then(Value::as_str)
            .filter(|error| !error.is_empty())
            .map(str::to_string);
        if (&frame, waiting, &bar_error) != (&self.frame, self.waiting, &self.bar_error) {
            self.frame = frame;
            self.waiting = waiting;
            self.bar_error = bar_error;
            cx.notify();
        }
    }

    pub fn set_props(
        &mut self,
        daemon: Option<Daemon>,
        props: &Props,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.daemon = daemon;
        if let Some(brightness) = props.brightness {
            self.brightness.update(cx, |slider, cx| {
                if slider.value().end().round() as u32 != brightness {
                    slider.set_value(brightness as f32, window, cx);
                }
            });
        }

        let Some(glow) = props.glow.clone() else {
            self.glow = None;
            self.mode_dropdown = None;
            self.controls.clear();
            self.control_subscriptions.clear();
            self.overlay = None;
            cx.notify();
            return;
        };
        let old = self.glow.replace(glow.clone());
        let modes_changed = old.as_ref().map(|old| &old.modes) != Some(&glow.modes);
        let mode_changed = old.as_ref().map(|old| &old.mode) != Some(&glow.mode);

        if modes_changed || self.mode_dropdown.is_none() {
            let entries = glow
                .modes
                .iter()
                .map(|mode| Choice::new(&mode.name, mode.title()))
                .collect();
            let dropdown = ui::dropdown(entries, &glow.mode, window, cx);
            self._subscriptions.truncate(1);
            self._subscriptions
                .push(ui::on_pick(&dropdown, window, cx, |this, mode, _, cx| {
                    // a change still waiting to be saved belongs to the mode being left
                    this.save_now(cx);
                    daemon::call(
                        this.daemon.as_ref(),
                        cx,
                        async move |proxy| proxy.set_glow_bar_mode(&mode, "").await,
                        Self::done,
                    );
                }));
            self.mode_dropdown = Some(dropdown);
        } else if mode_changed && let Some(dropdown) = &self.mode_dropdown {
            dropdown.update(cx, |dropdown, cx| {
                dropdown.set_selected_value(&glow.mode, window, cx)
            });
        }

        let saved = self
            .mode()
            .map(|mode| mode.values(glow.config.modes.get(&mode.name)))
            .unwrap_or_default();
        // while there's an unsaved change the controls are ahead of alloyd, leave them be
        let stale = !self.dirty
            && !model::same(
                &Value::Object(saved.clone()),
                &Value::Object(self.values.clone()),
            );
        if modes_changed || mode_changed || stale {
            self.dirty = false;
            self.save = None;
            self.values = saved;
            self.build_controls(window, cx);
        }

        let segments_changed = old.map(|old| old.segments) != Some(glow.segments);
        let overlays_stale = !self.overlay_dirty
            && (self.indicators != glow.config.indicators
                || self.reactions != glow.config.reactions);
        if self.overlay.is_none() || segments_changed || overlays_stale {
            self.overlay_dirty = false;
            self.overlay_save = None;
            self.indicators = glow.config.indicators.clone();
            self.reactions = glow.config.reactions.clone();
            self.build_overlay(window, cx);
        }
        cx.notify();
    }

    fn build_controls(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.controls.clear();
        self.control_subscriptions.clear();
        let params = self
            .mode()
            .map(|mode| mode.params.clone())
            .unwrap_or_default();
        for param in params {
            let name = param.name.clone();
            let value = self.values.get(&name).cloned().unwrap_or(Value::Null);
            let control = match param.kind.as_str() {
                "float" | "int" => {
                    let whole = param.kind == "int";
                    let (min, max) = (param.min.unwrap_or(0.0), param.max.unwrap_or(1.0));
                    let step = param
                        .step
                        .unwrap_or(if whole { 1.0 } else { (max - min) / 200.0 });
                    let slider = cx.new(|_| {
                        SliderState::new()
                            .min(min as f32)
                            .max(max as f32)
                            .step(step as f32)
                            .default_value(value.as_f64().unwrap_or(min) as f32)
                    });
                    self.control_subscriptions.push(cx.subscribe_in(
                        &slider,
                        window,
                        move |this, _, event: &SliderEvent, _, cx| match event {
                            SliderEvent::Change(value) => {
                                let value = if whole {
                                    json!(value.end().round() as i64)
                                } else {
                                    rounded(value.end())
                                };
                                this.values.insert(name.clone(), value);
                                this.changed(cx);
                            }
                            SliderEvent::Release(_) => this.save_now(cx),
                        },
                    ));
                    Control::Number {
                        param,
                        slider,
                        whole,
                    }
                }
                "bool" => Control::Bool { param },
                "colour" => {
                    let colour = model::colour(&value).unwrap_or_default();
                    let (picker, subscription) =
                        ui::colour_picker(colour, window, cx, move |this, colour, _, cx| {
                            this.values.insert(name.clone(), json!(colour));
                            this.changed(cx);
                        });
                    self.control_subscriptions.push(subscription);
                    Control::Colour { param, picker }
                }
                "colours" => {
                    let mut pickers = Vec::new();
                    for (index, colour) in model::colours(&value).into_iter().enumerate() {
                        let name = name.clone();
                        let (picker, subscription) =
                            ui::colour_picker(colour, window, cx, move |this, colour, _, cx| {
                                if let Some(slot) = this
                                    .values
                                    .get_mut(&name)
                                    .and_then(|list| list.get_mut(index))
                                {
                                    *slot = json!(colour);
                                    this.changed(cx);
                                }
                            });
                        self.control_subscriptions.push(subscription);
                        pickers.push(picker);
                    }
                    Control::Colours { param, pickers }
                }
                "choice" => {
                    let entries = model::choices(&param.options)
                        .into_iter()
                        .map(|(value, label)| Choice::new(value, label))
                        .collect();
                    let dropdown =
                        ui::dropdown(entries, value.as_str().unwrap_or_default(), window, cx);
                    self.control_subscriptions.push(ui::on_pick(
                        &dropdown,
                        window,
                        cx,
                        move |this, value, _, cx| {
                            this.values.insert(name.clone(), json!(value));
                            this.changed(cx);
                            this.save_now(cx);
                        },
                    ));
                    Control::Choice { param, dropdown }
                }
                _ => Control::Unknown { param },
            };
            self.controls.push(control);
        }
    }

    /// a control moved: show it on the bar now, save it once things settle
    fn changed(&mut self, cx: &mut Context<Self>) {
        self.dirty = true;
        self.preview(cx);
        self.save = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVE_AFTER).await;
            this.update(cx, |this, cx| this.save_now(cx)).ok();
        }));
        cx.notify();
    }

    /// one preview call at a time. a drag makes changes faster than the bus answers, so
    /// the ones in between are dropped and only the latest goes out
    fn preview(&mut self, cx: &mut Context<Self>) {
        if self.previewing {
            self.preview_again = true;
            return;
        }
        let Some(mode) = self.mode().map(|mode| mode.name.clone()) else {
            return;
        };
        self.previewing = true;
        let params = Value::Object(self.values.clone()).to_string();
        daemon::call(
            self.daemon.as_ref(),
            cx,
            async move |proxy| {
                proxy
                    .preview_glow_bar(&mode, &params, PREVIEW_SECONDS)
                    .await
            },
            |this, error, cx| {
                this.previewing = false;
                if error.is_some() {
                    this.done(error, cx);
                }
                if std::mem::take(&mut this.preview_again) {
                    this.preview(cx);
                }
            },
        );
    }

    fn save_now(&mut self, cx: &mut Context<Self>) {
        self.save = None;
        if !std::mem::take(&mut self.dirty) {
            return;
        }
        let Some(mode) = self.mode().map(|mode| mode.name.clone()) else {
            return;
        };
        let params = Value::Object(self.values.clone()).to_string();
        daemon::call(
            self.daemon.as_ref(),
            cx,
            async move |proxy| proxy.set_glow_bar_mode(&mode, &params).await,
            Self::done,
        );
    }

    fn build_overlay(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let segments = self.glow.as_ref().map_or(0, |glow| glow.segments);
        let mut subscriptions = Vec::new();

        let age = self
            .indicators
            .get("max_age_minutes")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let mut ages: Vec<Choice> = AGES
            .iter()
            .map(|(minutes, label)| Choice::new(minutes.to_string(), *label))
            .collect();
        if !AGES.iter().any(|(minutes, _)| *minutes == age) {
            ages.push(Choice::new(age.to_string(), format!("{age} minutes")));
        }
        let age = ui::dropdown(ages, &age.to_string(), window, cx);
        subscriptions.push(ui::on_pick(&age, window, cx, |this, minutes, _, cx| {
            let minutes: u64 = minutes.parse().unwrap_or(0);
            this.indicators
                .insert("max_age_minutes".into(), json!(minutes));
            this.overlay_changed(true, cx);
        }));

        let mut where_to = vec![Choice::new("-1", "Whole bar")];
        where_to.extend(
            (0..segments)
                .map(|index| Choice::new(index.to_string(), format!("Segment {}", index + 1))),
        );
        let saved_rules = self
            .indicators
            .get("rules")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut rules = Vec::new();
        for (index, rule) in saved_rules.iter().enumerate() {
            let empty = Map::new();
            let rule = rule.as_object().unwrap_or(&empty);

            let app = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("Any app")
                    .default_value(text(rule, "app"))
            });
            subscriptions.push(cx.subscribe_in(
                &app,
                window,
                move |this, input, event: &InputEvent, _, cx| {
                    if matches!(event, InputEvent::Change) {
                        let name = input.read(cx).value().to_string();
                        this.set_rule(index, "app", json!(name), false, cx);
                    }
                },
            ));

            let urgency =
                ui::dropdown(choices(URGENCY_MATCHES), &text(rule, "urgency"), window, cx);
            subscriptions.push(ui::on_pick(
                &urgency,
                window,
                cx,
                move |this, urgency, _, cx| {
                    this.set_rule(index, "urgency", json!(urgency), true, cx);
                },
            ));

            let at = rule.get("segment").and_then(Value::as_i64).unwrap_or(-1);
            let segment = ui::dropdown(where_to.clone(), &at.to_string(), window, cx);
            subscriptions.push(ui::on_pick(&segment, window, cx, move |this, at, _, cx| {
                let at: i64 = at.parse().unwrap_or(-1);
                this.set_rule(index, "segment", json!(at), true, cx);
            }));

            let (colour, subscription) = ui::colour_picker(
                map_colour(rule, "colour"),
                window,
                cx,
                move |this, colour, _, cx| this.set_rule(index, "colour", json!(colour), false, cx),
            );
            subscriptions.push(subscription);

            rules.push(RuleControls {
                app,
                urgency,
                segment,
                colour,
            });
        }

        let style = ui::dropdown(
            choices(REACTION_STYLES),
            &text(&self.reactions, "style"),
            window,
            cx,
        );
        subscriptions.push(ui::on_pick(&style, window, cx, |this, style, _, cx| {
            this.reactions.insert("style".into(), json!(style));
            this.overlay_changed(true, cx);
        }));

        let (colour, subscription) = ui::colour_picker(
            map_colour(&self.reactions, "colour"),
            window,
            cx,
            |this, colour, _, cx| {
                this.reactions.insert("colour".into(), json!(colour));
                this.overlay_changed(false, cx);
            },
        );
        subscriptions.push(subscription);

        let seconds = self
            .reactions
            .get("duration")
            .and_then(Value::as_f64)
            .unwrap_or(0.8);
        let duration = cx.new(|_| {
            SliderState::new()
                .min(0.2)
                .max(5.)
                .step(0.1)
                .default_value(seconds as f32)
        });
        subscriptions.push(cx.subscribe_in(
            &duration,
            window,
            |this, _, event: &SliderEvent, _, cx| match event {
                SliderEvent::Change(value) => {
                    this.reactions
                        .insert("duration".into(), rounded(value.end()));
                    this.overlay_changed(false, cx);
                }
                SliderEvent::Release(_) => this.save_overlay(cx),
            },
        ));

        let min_urgency = ui::dropdown(
            choices(URGENCIES),
            &text(&self.reactions, "min_urgency"),
            window,
            cx,
        );
        subscriptions.push(ui::on_pick(
            &min_urgency,
            window,
            cx,
            |this, urgency, _, cx| {
                this.reactions.insert("min_urgency".into(), json!(urgency));
                this.overlay_changed(true, cx);
            },
        ));

        self.overlay = Some(Overlay {
            age,
            rules,
            style,
            colour,
            duration,
            min_urgency,
            _subscriptions: subscriptions,
        });
    }

    fn rules_mut(&mut self) -> &mut Vec<Value> {
        let rules = self.indicators.entry("rules").or_insert_with(|| json!([]));
        if !rules.is_array() {
            *rules = json!([]);
        }
        rules.as_array_mut().expect("just made sure it's a list")
    }

    fn set_rule(
        &mut self,
        index: usize,
        key: &str,
        value: Value,
        now: bool,
        cx: &mut Context<Self>,
    ) {
        if let Some(rule) = self
            .rules_mut()
            .get_mut(index)
            .and_then(Value::as_object_mut)
        {
            rule.insert(key.to_string(), value);
            self.overlay_changed(now, cx);
        }
    }

    /// `now` for the things that change in one click. typing and dragging wait for a pause
    fn overlay_changed(&mut self, now: bool, cx: &mut Context<Self>) {
        self.overlay_dirty = true;
        if now {
            self.save_overlay(cx);
        } else {
            self.overlay_save = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(SAVE_AFTER).await;
                this.update(cx, |this, cx| this.save_overlay(cx)).ok();
            }));
        }
        cx.notify();
    }

    fn save_overlay(&mut self, cx: &mut Context<Self>) {
        self.overlay_save = None;
        if !std::mem::take(&mut self.overlay_dirty) {
            return;
        }
        let settings =
            json!({"indicators": self.indicators, "reactions": self.reactions}).to_string();
        daemon::call(
            self.daemon.as_ref(),
            cx,
            async move |proxy| proxy.set_glow_bar_overlays(&settings).await,
            |this, error, cx| {
                this.overlay_error = error;
                cx.notify();
            },
        );
    }

    fn strip(&self, cx: &mut Context<Self>) -> Div {
        let segments = self.glow.as_ref().map_or(4, |glow| glow.segments.max(1));
        let dark = cx.theme().muted_foreground.opacity(0.25);
        v_flex()
            .gap_2()
            .child(
                // the bar itself is a dark strip, so the picture of it is dark in both themes
                h_flex()
                    .gap_1()
                    .p_3()
                    .rounded(cx.theme().radius_lg)
                    .bg(gpui_kit::black())
                    .children((0..segments).map(|index| {
                        let colour = self
                            .frame
                            .as_ref()
                            .and_then(|frame| frame.get(index))
                            .map_or(dark, |colour| ui::hsla(*colour));
                        div().flex_1().h(px(12.)).rounded_full().bg(colour)
                    })),
            )
            // with no frame from alloyd the firmware has the bar
            .children(
                self.frame
                    .is_none()
                    .then(|| ui::muted("Firmware controlled", cx).text_xs()),
            )
    }

    fn control(&self, control: &Control, cx: &mut Context<Self>) -> Div {
        match control {
            Control::Number {
                param,
                slider,
                whole,
            } => {
                let value = slider.read(cx).value().end();
                let shown = match (whole, param.max.unwrap_or(1.0) >= 10.0) {
                    (true, _) => format!("{value:.0}"),
                    (false, true) => format!("{value:.1}"),
                    (false, false) => format!("{value:.2}"),
                };
                ui::row(
                    param.title(),
                    None,
                    ui::number(param.title(), slider, shown, cx),
                    cx,
                )
            }
            Control::Bool { param } => {
                let name = param.name.clone();
                ui::row(
                    param.title(),
                    None,
                    Switch::new(SharedString::from(format!("param-{name}")))
                        .checked(flag(&self.values, &name))
                        .accessibility_label(param.title())
                        .on_click(cx.listener(move |this, on: &bool, _, cx| {
                            this.values.insert(name.clone(), json!(*on));
                            this.changed(cx);
                            this.save_now(cx);
                        })),
                    cx,
                )
            }
            Control::Colour { param, picker } => {
                ui::row(param.title(), None, ui::swatch(picker, param.title()), cx)
            }
            Control::Colours { param, pickers } => {
                let (least, most) = (param.min_count.unwrap_or(1), param.max_count.unwrap_or(8));
                let name = param.name.clone();
                let add = (pickers.len() < most).then(|| {
                    let name = name.clone();
                    Button::new("add-colour")
                        .icon(IconName::Plus)
                        .ghost()
                        .small()
                        .tooltip("Add a colour")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.resize_colours(&name, true, window, cx)
                        }))
                });
                let remove = (pickers.len() > least).then(|| {
                    Button::new("remove-colour")
                        .icon(IconName::Minus)
                        .ghost()
                        .small()
                        .tooltip("Remove the last colour")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.resize_colours(&name, false, window, cx)
                        }))
                });
                ui::row(
                    param.title(),
                    None,
                    h_flex()
                        .gap_1()
                        .children(pickers.iter().enumerate().map(|(index, picker)| {
                            ui::swatch(picker, format!("{} {}", param.title(), index + 1))
                        }))
                        .children(remove)
                        .children(add),
                    cx,
                )
            }
            Control::Choice { param, dropdown } => ui::row(
                param.title(),
                None,
                Select::new(dropdown)
                    .small()
                    .accessibility_label(param.title())
                    .w(px(180.)),
                cx,
            ),
            Control::Unknown { param } => ui::row(
                param.title(),
                None,
                ui::muted("This setting needs a newer Alloy", cx),
                cx,
            ),
        }
    }

    fn resize_colours(
        &mut self,
        name: &str,
        grow: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(list) = self.values.get_mut(name).and_then(Value::as_array_mut) else {
            return;
        };
        if grow {
            let last = list.last().cloned().unwrap_or(json!("#ffffff"));
            list.push(last);
        } else {
            list.pop();
        }
        self.build_controls(window, cx);
        self.changed(cx);
        self.save_now(cx);
    }

    fn mode_card(&self, cx: &mut Context<Self>) -> Div {
        let mut card = ui::card(cx).child(self.strip(cx));
        if let Some(error) = &self.bar_error {
            card = card.child(Alert::warning("bar-error", error.clone()));
        }
        card = card.child(ui::row(
            "Brightness",
            None,
            ui::number(
                "Brightness",
                &self.brightness,
                format!(
                    "{:.0}%",
                    self.brightness.read(cx).value().end() / 255.0 * 100.0
                ),
                cx,
            ),
            cx,
        ));
        if let Some(dropdown) = &self.mode_dropdown {
            card = card.child(ui::row(
                "Mode",
                None,
                Select::new(dropdown)
                    .accessibility_label("Mode")
                    .w(px(180.)),
                cx,
            ));
        }
        card.children(
            self.controls
                .iter()
                .map(|control| self.control(control, cx)),
        )
        .children(ui::problem(&self.error, cx))
        .child(
            h_flex().child(
                Button::new("firmware")
                    .label("Give the bar back to the firmware")
                    .outline()
                    .small()
                    .disabled(self.mode().is_some_and(|mode| mode.name == "auto"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.dirty = false;
                        this.save = None;
                        daemon::call(
                            this.daemon.as_ref(),
                            cx,
                            async move |proxy| proxy.set_glow_bar_auto().await,
                            Self::done,
                        );
                    })),
            ),
        )
    }

    fn overlay_switch(
        &self,
        label: &'static str,
        id: &'static str,
        indicators: bool,
        key: &'static str,
        cx: &mut Context<Self>,
    ) -> Switch {
        let map = if indicators {
            &self.indicators
        } else {
            &self.reactions
        };
        Switch::new(id)
            .checked(flag(map, key))
            .accessibility_label(label)
            .on_click(cx.listener(move |this, on: &bool, _, cx| {
                let map = if indicators {
                    &mut this.indicators
                } else {
                    &mut this.reactions
                };
                map.insert(key.into(), json!(*on));
                this.overlay_changed(true, cx);
            }))
    }

    fn waiting_card(&self, overlay: &Overlay, cx: &mut Context<Self>) -> Div {
        let waiting = match self.waiting {
            0 => "0 waiting".to_string(),
            1 => "1 waiting".to_string(),
            many => format!("{many} waiting"),
        };
        let rule_row = |(index, rule): (usize, &RuleControls)| {
            let pulse = self
                .indicators
                .get("rules")
                .and_then(|rules| rules.get(index)?.get("pulse")?.as_bool())
                .unwrap_or(false);
            h_flex()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .min_w(px(120.))
                        .child(Input::new(&rule.app).small().aria_label("App")),
                )
                // a select takes all the width it's offered, so each gets a box of its own
                .child(
                    div().w(px(112.)).flex_none().child(
                        Select::new(&rule.urgency)
                            .small()
                            .accessibility_label("Urgency"),
                    ),
                )
                .child(
                    div().w(px(132.)).flex_none().child(
                        Select::new(&rule.segment)
                            .small()
                            .accessibility_label("Where on the bar"),
                    ),
                )
                .child(ui::swatch(&rule.colour, "Rule colour"))
                .child(
                    Switch::new(("pulse", index))
                        .checked(pulse)
                        .label("Pulse")
                        .small()
                        .on_click(cx.listener(move |this, on: &bool, _, cx| {
                            this.set_rule(index, "pulse", json!(*on), true, cx)
                        })),
                )
                .child(
                    Button::new(("remove-rule", index))
                        .icon(IconName::Trash)
                        .ghost()
                        .small()
                        .tooltip("Remove this rule")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            let rules = this.rules_mut();
                            if index < rules.len() {
                                rules.remove(index);
                            }
                            this.build_overlay(window, cx);
                            this.overlay_changed(true, cx);
                        })),
                )
        };
        let rules: Vec<Div> = overlay.rules.iter().enumerate().map(rule_row).collect();

        ui::card(cx)
            .child(ui::row(
                "Light the bar while notifications wait",
                Some(waiting.into()),
                self.overlay_switch(
                    "Light the bar while notifications wait",
                    "indicators",
                    true,
                    "enabled",
                    cx,
                ),
                cx,
            ))
            .child(ui::row(
                "Keep a notification after its popup closes",
                None,
                self.overlay_switch(
                    "Keep a notification after its popup closes",
                    "keep-expired",
                    true,
                    "keep_expired",
                    cx,
                ),
                cx,
            ))
            .child(ui::row(
                "Forget a notification after",
                None,
                Select::new(&overlay.age)
                    .small()
                    .accessibility_label("Forget a notification after")
                    .w(px(180.)),
                cx,
            ))
            .child(
                v_flex()
                    .gap_2()
                    .child(ui::heading("Rules"))
                    .child(
                        ui::muted(
                            "The first rule that matches a notification is used. An empty app matches any.",
                            cx,
                        )
                        .text_xs(),
                    )
                    .children(rules)
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                Button::new("add-rule")
                                    .label("Add a rule")
                                    .icon(IconName::Plus)
                                    .outline()
                                    .small()
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        let last = this
                                            .glow
                                            .as_ref()
                                            .map_or(0, |glow| glow.segments.saturating_sub(1));
                                        this.rules_mut().push(json!({
                                            "app": "", "urgency": "any", "segment": last,
                                            "colour": "#00a0ff", "pulse": false,
                                        }));
                                        this.build_overlay(window, cx);
                                        this.overlay_changed(true, cx);
                                    })),
                            )
                            .child(
                                Button::new("clear-waiting")
                                    .label("Clear waiting")
                                    .ghost()
                                    .small()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        daemon::call(
                                            this.daemon.as_ref(),
                                            cx,
                                            async move |proxy| {
                                                proxy.clear_pending_notifications().await
                                            },
                                            |this, error, cx| {
                                                this.overlay_error = error;
                                                cx.notify();
                                            },
                                        );
                                    })),
                            ),
                    ),
            )
    }

    fn arrival_card(&self, overlay: &Overlay, cx: &mut Context<Self>) -> Div {
        let seconds = overlay.duration.read(cx).value().end();
        ui::card(cx)
            .child(ui::row(
                "React when a notification arrives",
                None,
                self.overlay_switch(
                    "React when a notification arrives",
                    "reactions",
                    false,
                    "enabled",
                    cx,
                ),
                cx,
            ))
            .child(ui::row(
                "Style",
                None,
                Select::new(&overlay.style)
                    .small()
                    .accessibility_label("Reaction style")
                    .w(px(180.)),
                cx,
            ))
            .child(ui::row(
                "Colour",
                None,
                ui::swatch(&overlay.colour, "Reaction colour"),
                cx,
            ))
            .child(ui::row(
                "Length",
                None,
                ui::number("Length", &overlay.duration, format!("{seconds:.1} s"), cx),
                cx,
            ))
            .child(ui::row(
                "Least urgent notification to react to",
                None,
                Select::new(&overlay.min_urgency)
                    .small()
                    .accessibility_label("Least urgent notification to react to")
                    .w(px(180.)),
                cx,
            ))
    }
}

impl Render for GlowBar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let page = ui::page("Glow bar");
        let mut page = page.child(self.mode_card(cx));
        let notice: Option<AnyElement> = match (&self.glow, &self.overlay) {
            (Some(_), Some(overlay)) => {
                page = page
                    .child(ui::heading("Notifications"))
                    .child(self.waiting_card(overlay, cx))
                    .child(self.arrival_card(overlay, cx))
                    .children(ui::problem(&self.overlay_error, cx));
                None
            }
            _ => Some(
                Alert::info(
                    "old",
                    "Modes and notification lights need a newer alloyd. Brightness and handing \
                     the bar back to the firmware work with this one.",
                )
                .into_any_element(),
            ),
        };
        page.children(notice)
    }
}
