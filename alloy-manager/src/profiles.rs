//! the thermal profile editor. built-in profiles are shown read-only, custom ones can be
//! edited: each rule is a sensor, one thing it limits, and steps drawn as a curve.

use gpui_kit::assets::IconName;
use gpui_kit::component::alert::Alert;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::select::Select;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::tag::Tag;
use gpui_kit::component::{ActiveTheme, Disableable, Sizable, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, BorderStyle, Bounds, Context, DispatchPhase, Div, ElementId, Entity, Hsla,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PathBuilder, Pixels, Point,
    SharedString, Subscription, TestSupportExt, Window, canvas, div, point, px, quad, relative,
    size,
};
use serde_json::{Map, Value, json};

use crate::daemon::{self, Daemon};
use crate::model::{Limits, Profile, Props, Rule, sentence};
use crate::ui::{self, Choice, Dropdown};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Cpu,
    Gpu,
    Fan,
}

/// (kind, the rule's key, what the dropdown calls it, the steps table's column)
const KINDS: &[(Kind, &str, &str, &str)] = &[
    (Kind::Cpu, "cpu_max_khz", "CPU speed", "CPU limit"),
    (Kind::Gpu, "gpu_max_hz", "GPU speed", "GPU limit"),
    (
        Kind::Fan,
        "fan_duty",
        "Fan speed (a minimum)",
        "Fan at least",
    ),
];

impl Kind {
    fn key(self) -> &'static str {
        KINDS.iter().find(|kind| kind.0 == self).unwrap().1
    }

    fn label(self) -> &'static str {
        KINDS.iter().find(|kind| kind.0 == self).unwrap().2
    }

    fn column(self) -> &'static str {
        KINDS.iter().find(|kind| kind.0 == self).unwrap().3
    }

    fn show(self, value: f64) -> String {
        match self {
            Kind::Cpu => format!("{:.2} GHz", value / 1e6),
            Kind::Gpu => format!("{:.0} MHz", value / 1e6),
            Kind::Fan => format!("{:.0}%", value / 255.0 * 100.0),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Step {
    at: f64,
    /// how far below `at` the sensor has to fall before the step lets go
    back: f64,
    value: f64,
}

struct RuleDraft {
    sensor: String,
    kind: Kind,
    steps: Vec<Step>,
    poweroff_at: Option<f64>,
    sensor_dropdown: Dropdown,
    kind_dropdown: Dropdown,
}

/// where values sit on a rule's chart, and which values a limit can take
#[derive(Clone)]
struct Scale {
    kind: Kind,
    coolest: f64,
    hottest: f64,
    low: f64,
    high: f64,
    /// the frequencies the hardware has, lowest first. empty for the fan
    allowed: Vec<f64>,
}

impl Scale {
    fn new(kind: Kind, limits: &Limits, steps: &[Step]) -> Scale {
        let mut allowed = match kind {
            Kind::Cpu => limits.cpu_khz.clone(),
            Kind::Gpu => limits.gpu_hz.clone(),
            Kind::Fan => Vec::new(),
        };
        if kind != Kind::Fan && allowed.is_empty() {
            // alloyd didn't say what the hardware can do. the values already in the rule
            // are at least known to be real
            allowed = steps.iter().map(|step| step.value).collect();
            allowed.sort_by(f64::total_cmp);
            allowed.dedup();
        }
        let (low, high) = match (kind, allowed.first(), allowed.last()) {
            (Kind::Fan, _, _) | (_, None, _) | (_, _, None) => (0.0, 255.0),
            // a little room under the lowest frequency so its point isn't on the edge
            (_, Some(low), Some(high)) => (low - (high - low) * 0.12, *high),
        };
        Scale {
            kind,
            coolest: limits.threshold_min,
            hottest: limits.threshold_max,
            low,
            high,
            allowed,
        }
    }

    /// what applies below the first step: full speed, or the fans left to the firmware
    fn idle(&self) -> f64 {
        match self.kind {
            Kind::Fan => 0.0,
            _ => self.high,
        }
    }

    fn x(&self, bounds: Bounds<Pixels>, degrees: f64) -> Pixels {
        let along = (degrees - self.coolest) / (self.hottest - self.coolest);
        bounds.origin.x + bounds.size.width * along.clamp(0.0, 1.0) as f32
    }

    fn y(&self, bounds: Bounds<Pixels>, value: f64) -> Pixels {
        let up = (value - self.low) / (self.high - self.low);
        bounds.origin.y + bounds.size.height * (1.0 - up.clamp(0.0, 1.0)) as f32
    }

    fn degrees_at(&self, bounds: Bounds<Pixels>, x: Pixels) -> f64 {
        let along = f32::from(x - bounds.origin.x) / f32::from(bounds.size.width);
        (self.coolest + along as f64 * (self.hottest - self.coolest)).round()
    }

    fn value_at(&self, bounds: Bounds<Pixels>, y: Pixels) -> f64 {
        let up = 1.0 - f32::from(y - bounds.origin.y) / f32::from(bounds.size.height);
        self.snap(self.low + up as f64 * (self.high - self.low))
    }

    fn snap(&self, value: f64) -> f64 {
        if self.allowed.is_empty() {
            // whole steps of 5%
            let percent = (value / 255.0 * 20.0).round().clamp(0.0, 20.0) * 5.0;
            return (percent * 2.55).round();
        }
        *self
            .allowed
            .iter()
            .min_by(|a, b| (*a - value).abs().total_cmp(&(*b - value).abs()))
            .expect("allowed isn't empty here")
    }

    /// the next value up or down from this one
    fn nudge(&self, value: f64, up: bool) -> f64 {
        if self.allowed.is_empty() {
            let change = if up { 12.75 } else { -12.75 };
            return self.snap(value + change);
        }
        let index = self
            .allowed
            .iter()
            .position(|allowed| *allowed == self.snap(value))
            .unwrap_or(0);
        let next = if up {
            (index + 1).min(self.allowed.len() - 1)
        } else {
            index.saturating_sub(1)
        };
        self.allowed[next]
    }

    /// a reasonable value for a step added after `last`
    fn following(&self, last: Option<f64>) -> f64 {
        match (self.kind, last) {
            (Kind::Fan, Some(last)) => self.snap(last + 38.0),
            (Kind::Fan, None) => self.snap(153.0),
            (_, Some(last)) => self.nudge(last, false),
            (_, None) => self.high,
        }
    }
}

/// what a stepper's buttons do: true for up
type Nudge = Box<dyn Fn(&mut Profiles, bool, &mut Context<Profiles>)>;

pub struct Profiles {
    daemon: Option<Daemon>,
    profiles: Option<Vec<Profile>>,
    limits: Limits,
    active: String,
    temps: Map<String, Value>,
    selected: String,
    /// the selected profile as it was when the draft was made from it
    source: Option<Profile>,
    rules: Vec<RuleDraft>,
    dirty: bool,
    /// (rule, step) of the point being dragged on a chart
    dragging: Option<(usize, usize)>,
    profile_dropdown: Option<Dropdown>,
    description: Entity<InputState>,
    copy_name: Entity<InputState>,
    error: Option<String>,
    rule_subscriptions: Vec<Subscription>,
    _subscriptions: Vec<Subscription>,
}

fn rule_drafts(rule: &Rule) -> Vec<(Kind, Vec<Step>, Option<f64>)> {
    let lists = [
        (Kind::Cpu, &rule.cpu_max_khz),
        (Kind::Gpu, &rule.gpu_max_hz),
        (Kind::Fan, &rule.fan_duty),
    ];
    let mut out = Vec::new();
    for (kind, values) in lists {
        let Some(values) = values else {
            continue;
        };
        let steps = rule
            .thresholds
            .iter()
            .zip(values)
            .enumerate()
            .map(|(index, (at, value))| Step {
                at: *at,
                back: rule.hysteresis.get(index).copied().unwrap_or(3.0),
                value: *value,
            })
            .collect();
        // a rule that limits two things is shown as two. the power-off goes with the first
        let poweroff = if out.is_empty() {
            rule.poweroff_at
        } else {
            None
        };
        out.push((kind, steps, poweroff));
    }
    out
}

impl Profiles {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let description = cx.new(|cx| InputState::new(window, cx).placeholder("Description"));
        let copy_name = cx.new(|cx| InputState::new(window, cx).placeholder("name-for-the-copy"));
        let subscription = cx.subscribe_in(
            &description,
            window,
            |this, _, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) && !this.builtin() {
                    this.dirty = true;
                    cx.notify();
                }
            },
        );
        Profiles {
            daemon: None,
            profiles: None,
            limits: Limits::default(),
            active: String::new(),
            temps: Map::new(),
            selected: String::new(),
            source: None,
            rules: Vec::new(),
            dirty: false,
            dragging: None,
            profile_dropdown: None,
            description,
            copy_name,
            error: None,
            rule_subscriptions: Vec::new(),
            _subscriptions: vec![subscription],
        }
    }

    fn builtin(&self) -> bool {
        self.source.as_ref().is_none_or(|profile| profile.builtin)
    }

    pub fn set_temps(&mut self, temps: Map<String, Value>, cx: &mut Context<Self>) {
        if self.temps != temps {
            self.temps = temps;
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
        self.limits = props.limits.clone();
        self.active = props.thermal_profile.clone();
        let names = |profiles: &Option<Vec<Profile>>| -> Vec<String> {
            profiles
                .iter()
                .flatten()
                .map(|profile| profile.name.clone())
                .collect()
        };
        let listed = names(&self.profiles) != names(&props.profiles);
        self.profiles = props.profiles.clone();
        let all = self.profiles.clone().unwrap_or_default();

        if !all.iter().any(|profile| profile.name == self.selected) {
            self.dirty = false;
            self.selected = match all.iter().find(|profile| profile.name == self.active) {
                Some(active) => active.name.clone(),
                None => all
                    .first()
                    .map(|first| first.name.clone())
                    .unwrap_or_default(),
            };
        }
        if listed {
            self.build_profile_dropdown(window, cx);
        }
        let current = all.iter().find(|profile| profile.name == self.selected);
        // an unsaved edit stays. anything else follows what alloyd has
        if !self.dirty && self.source.as_ref() != current {
            self.load(current.cloned(), window, cx);
        }
        cx.notify();
    }

    fn build_profile_dropdown(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let entries = self
            .profiles
            .iter()
            .flatten()
            .map(|profile| {
                let label = if profile.builtin {
                    format!("{} (built-in)", sentence(&profile.name))
                } else {
                    sentence(&profile.name)
                };
                Choice::new(&profile.name, label)
            })
            .collect();
        let dropdown = ui::dropdown(entries, &self.selected, window, cx);
        self._subscriptions.truncate(1);
        self._subscriptions.push(ui::on_pick(
            &dropdown,
            window,
            cx,
            |this, name, window, cx| this.select(name, window, cx),
        ));
        self.profile_dropdown = Some(dropdown);
    }

    fn select(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        let profile = self
            .profiles
            .iter()
            .flatten()
            .find(|profile| profile.name == name)
            .cloned();
        self.selected = name;
        self.error = None;
        self.load(profile, window, cx);
        cx.notify();
    }

    /// starts a fresh draft from a profile
    fn load(&mut self, profile: Option<Profile>, window: &mut Window, cx: &mut Context<Self>) {
        self.dirty = false;
        self.dragging = None;
        self.rules.clear();
        self.rule_subscriptions.clear();
        let description = profile
            .as_ref()
            .map(|profile| profile.description.clone())
            .unwrap_or_default();
        self.description
            .update(cx, |input, cx| input.set_value(description, window, cx));
        for rule in profile.iter().flat_map(|profile| &profile.rules) {
            for (kind, steps, poweroff_at) in rule_drafts(rule) {
                self.push_rule(rule.sensor.clone(), kind, steps, poweroff_at, window, cx);
            }
        }
        self.source = profile;
        // set_value above reports a change like typing does
        self.dirty = false;
    }

    fn push_rule(
        &mut self,
        sensor: String,
        kind: Kind,
        steps: Vec<Step>,
        poweroff_at: Option<f64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let index = self.rules.len();
        let mut sensors: Vec<Choice> = self
            .limits
            .sensors
            .iter()
            .map(|sensor| Choice::new(&sensor.name, self.limits.sensor_label(&sensor.name)))
            .collect();
        if !sensors.iter().any(|choice| choice.value == sensor) {
            sensors.push(Choice::new(&sensor, sentence(&sensor)));
        }
        let sensor_dropdown = ui::dropdown(sensors, &sensor, window, cx);
        self.rule_subscriptions.push(ui::on_pick(
            &sensor_dropdown,
            window,
            cx,
            move |this, sensor, _, cx| {
                if let Some(rule) = this.rules.get_mut(index) {
                    rule.sensor = sensor;
                    this.edited(cx);
                }
            },
        ));
        let kinds = KINDS
            .iter()
            .map(|(_, key, label, _)| Choice::new(*key, *label))
            .collect();
        let kind_dropdown = ui::dropdown(kinds, kind.key(), window, cx);
        self.rule_subscriptions.push(ui::on_pick(
            &kind_dropdown,
            window,
            cx,
            move |this, key, _, cx| this.set_kind(index, &key, cx),
        ));
        self.rules.push(RuleDraft {
            sensor,
            kind,
            steps,
            poweroff_at,
            sensor_dropdown,
            kind_dropdown,
        });
    }

    fn edited(&mut self, cx: &mut Context<Self>) {
        self.dirty = true;
        self.error = None;
        cx.notify();
    }

    /// a rule's steps keep their temperatures when it starts limiting something else, but
    /// the values mean nothing in the new unit, so they start over
    fn set_kind(&mut self, index: usize, key: &str, cx: &mut Context<Self>) {
        let Some(kind) = KINDS.iter().find(|kind| kind.1 == key).map(|kind| kind.0) else {
            return;
        };
        let limits = self.limits.clone();
        let Some(rule) = self.rules.get_mut(index) else {
            return;
        };
        if rule.kind == kind {
            return;
        }
        rule.kind = kind;
        let scale = Scale::new(kind, &limits, &[]);
        let mut last = None;
        for step in &mut rule.steps {
            step.value = scale.following(last);
            last = Some(step.value);
        }
        self.edited(cx);
    }

    fn scale(&self, rule: &RuleDraft) -> Scale {
        Scale::new(rule.kind, &self.limits, &rule.steps)
    }

    /// moves a step, keeping it between its neighbours
    fn move_step(&mut self, rule: usize, step: usize, at: f64, cx: &mut Context<Self>) {
        let (coolest, hottest) = (self.limits.threshold_min, self.limits.threshold_max);
        let Some(steps) = self.rules.get_mut(rule).map(|rule| &mut rule.steps) else {
            return;
        };
        let above = match step {
            0 => coolest,
            _ => steps[step - 1].at + 1.0,
        };
        let below = steps.get(step + 1).map_or(hottest, |next| next.at - 1.0);
        if step >= steps.len() || above > below {
            return;
        }
        let at = at.clamp(above, below);
        if steps[step].at != at {
            steps[step].at = at;
            self.edited(cx);
        }
    }

    /// sets a step's limit, kept in line with its neighbours: alloyd wants cpu and gpu
    /// limits to only tighten as it gets hotter and the fan floor to only rise
    fn set_value(&mut self, rule: usize, step: usize, value: f64, cx: &mut Context<Self>) {
        let Some(rule) = self.rules.get_mut(rule) else {
            return;
        };
        if step >= rule.steps.len() {
            return;
        }
        let cooler = step.checked_sub(1).map(|at| rule.steps[at].value);
        let hotter = rule.steps.get(step + 1).map(|next| next.value);
        let (least, most) = match rule.kind {
            Kind::Fan => (cooler, hotter),
            _ => (hotter, cooler),
        };
        let value = value
            .max(least.unwrap_or(f64::MIN))
            .min(most.unwrap_or(f64::MAX));
        if rule.steps[step].value != value {
            rule.steps[step].value = value;
            self.edited(cx);
        }
    }

    fn add_step(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(rule) = self.rules.get(index) else {
            return;
        };
        let scale = self.scale(rule);
        let last = rule.steps.last().cloned();
        let at = last.as_ref().map_or(70.0, |last| last.at + 5.0);
        if at > self.limits.threshold_max {
            self.error = Some(format!(
                "The last step is already near {:.0} °C, the highest a step can go. \
                 Move it down to make room.",
                self.limits.threshold_max
            ));
            cx.notify();
            return;
        }
        let value = scale.following(last.map(|last| last.value));
        self.rules[index].steps.push(Step {
            at,
            back: 3.0,
            value,
        });
        self.edited(cx);
    }

    fn add_rule(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let sensor = self
            .limits
            .sensors
            .first()
            .map(|sensor| sensor.name.clone())
            .unwrap_or_default();
        let scale = Scale::new(Kind::Fan, &self.limits, &[]);
        let step = Step {
            at: 70.0,
            back: 4.0,
            value: scale.following(None),
        };
        self.push_rule(sensor, Kind::Fan, vec![step], None, window, cx);
        self.edited(cx);
    }

    fn remove_rule(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if index >= self.rules.len() {
            return;
        }
        // the dropdowns know their rule by position, so they're all made again
        let kept = std::mem::take(&mut self.rules);
        self.rule_subscriptions.clear();
        for (at, rule) in kept.into_iter().enumerate() {
            if at != index {
                self.push_rule(
                    rule.sensor,
                    rule.kind,
                    rule.steps,
                    rule.poweroff_at,
                    window,
                    cx,
                );
            }
        }
        self.edited(cx);
    }

    /// the draft as alloyd takes it. rules that only differ in what they limit go back
    /// together, which is how they'd be written by hand and keeps under the rule count
    fn body(&self, cx: &App) -> String {
        let mut rules: Vec<Value> = Vec::new();
        for rule in &self.rules {
            let list =
                |pick: fn(&Step) -> f64| -> Vec<f64> { rule.steps.iter().map(pick).collect() };
            let thresholds = json!(list(|step| step.at));
            let hysteresis = json!(list(|step| step.back));
            let values = json!(list(|step| step.value));
            let twin = rules.iter_mut().find(|other| {
                other["sensor"] == json!(rule.sensor)
                    && other["thresholds"] == thresholds
                    && other["hysteresis"] == hysteresis
                    && other.get(rule.kind.key()).is_none()
            });
            let entry = match twin {
                Some(twin) => twin,
                None => {
                    rules.push(json!({
                        "sensor": rule.sensor,
                        "thresholds": thresholds,
                        "hysteresis": hysteresis,
                    }));
                    rules.last_mut().expect("just pushed")
                }
            };
            entry[rule.kind.key()] = values;
            if let Some(poweroff_at) = rule.poweroff_at {
                entry["poweroff_at"] = json!(poweroff_at);
            }
        }
        json!({
            "description": self.description.read(cx).value().to_string(),
            "rules": rules,
        })
        .to_string()
    }

    fn save_as(&mut self, name: String, cx: &mut Context<Self>) {
        let body = self.body(cx);
        let saved = name.clone();
        daemon::call(
            self.daemon.as_ref(),
            cx,
            async move |proxy| proxy.set_custom_thermal_profile(&name, &body).await,
            move |this, error, cx| {
                if error.is_none() {
                    // the new list arrives as a property change and picks this up
                    this.dirty = false;
                    this.source = None;
                    this.selected = saved;
                }
                this.error = error;
                cx.notify();
            },
        );
    }

    fn duplicate(&mut self, cx: &mut Context<Self>) {
        let name = self.copy_name.read(cx).value().trim().to_string();
        let fine = (1..=24).contains(&name.len())
            && name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        if !fine {
            self.error = Some(
                "Give the copy a name first: 1 to 24 characters, lowercase letters, digits \
                 and dashes."
                    .into(),
            );
            cx.notify();
            return;
        }
        if self
            .profiles
            .iter()
            .flatten()
            .any(|profile| profile.name == name)
        {
            self.error = Some(format!("There's already a profile called {name}."));
            cx.notify();
            return;
        }
        self.save_as(name, cx);
    }

    fn delete(&mut self, cx: &mut Context<Self>) {
        let name = self.selected.clone();
        daemon::call(
            self.daemon.as_ref(),
            cx,
            async move |proxy| proxy.delete_custom_thermal_profile(&name).await,
            |this, error, cx| {
                if error.is_none() {
                    this.dirty = false;
                }
                this.error = error;
                cx.notify();
            },
        );
    }

    fn chart(&self, index: usize, rule: &RuleDraft, cx: &mut Context<Self>) -> Div {
        let scale = self.scale(rule);
        let steps = rule.steps.clone();
        let now = self.temps.get(&rule.sensor).and_then(Value::as_f64);
        let editable = !self.builtin();
        let dragging = self
            .dragging
            .filter(|(of, _)| *of == index)
            .map(|(_, step)| step);
        let this = cx.entity().downgrade();
        let line = cx.theme().primary;
        let grid = cx.theme().border;
        let marker = cx.theme().warning;
        let surface = cx.theme().background;

        let paint_scale = scale.clone();
        let plot = canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                let scale = paint_scale;
                paint_chart(
                    bounds,
                    &scale,
                    &steps,
                    now,
                    dragging,
                    [line, grid, marker, surface],
                    window,
                );
                if !editable {
                    return;
                }
                let points: Vec<Point<Pixels>> = steps
                    .iter()
                    .map(|step| point(scale.x(bounds, step.at), scale.y(bounds, step.value)))
                    .collect();
                let entity = this.clone();
                window.on_mouse_event(move |event: &MouseDownEvent, phase, _, cx| {
                    if phase != DispatchPhase::Bubble
                        || event.button != MouseButton::Left
                        || !bounds.contains(&event.position)
                    {
                        return;
                    }
                    let near = |at: &Point<Pixels>| {
                        let (dx, dy) = (
                            f32::from(at.x - event.position.x),
                            f32::from(at.y - event.position.y),
                        );
                        dx * dx + dy * dy
                    };
                    let nearest = points
                        .iter()
                        .enumerate()
                        .min_by(|a, b| near(a.1).total_cmp(&near(b.1)))
                        .filter(|(_, at)| near(at) < 14.0 * 14.0);
                    if let Some((step, _)) = nearest {
                        entity
                            .update(cx, |this, cx| {
                                this.dragging = Some((index, step));
                                cx.notify();
                            })
                            .ok();
                    }
                });
                let Some(step) = dragging else {
                    return;
                };
                let entity = this.clone();
                let move_scale = scale.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                    if phase != DispatchPhase::Bubble {
                        return;
                    }
                    let at = move_scale.degrees_at(bounds, event.position.x);
                    let value = move_scale.value_at(bounds, event.position.y);
                    entity
                        .update(cx, |this, cx| {
                            this.move_step(index, step, at, cx);
                            this.set_value(index, step, value, cx);
                        })
                        .ok();
                });
                let entity = this.clone();
                window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
                    if phase == DispatchPhase::Bubble {
                        entity
                            .update(cx, |this, cx| {
                                this.dragging = None;
                                cx.notify();
                            })
                            .ok();
                    }
                });
            },
        )
        .size_full();

        let top = match rule.kind {
            Kind::Fan => "100%".to_string(),
            _ => "No limit".to_string(),
        };
        let bottom = match rule.kind {
            Kind::Fan => "0%".to_string(),
            _ => scale
                .allowed
                .first()
                .map_or(String::new(), |lowest| rule.kind.show(*lowest)),
        };
        let span = scale.hottest - scale.coolest;
        let ticks = (0..)
            .map(|tick| (scale.coolest / 20.0).ceil() * 20.0 + tick as f64 * 20.0)
            .take_while(|degrees| *degrees <= scale.hottest);
        let sensor = self.limits.sensor_label(&rule.sensor);
        let where_now = match (now, rule.steps.first()) {
            (None, _) => format!("{sensor}: no reading"),
            (Some(now), None) => format!("{sensor}: {now:.1} °C"),
            (Some(now), Some(first)) if now < first.at => {
                format!("{sensor}: {now:.1} °C, below step 1")
            }
            (Some(now), Some(_)) => {
                let reached = rule.steps.iter().filter(|step| now >= step.at).count();
                format!("{sensor}: {now:.1} °C, step {reached}")
            }
        };

        v_flex()
            .flex_1()
            .min_w_0()
            .gap_1()
            .child(
                h_flex()
                    .items_stretch()
                    .gap_2()
                    .child(
                        v_flex()
                            .w(px(60.))
                            .justify_between()
                            .items_end()
                            .child(ui::muted(top, cx).text_xs())
                            .child(ui::muted(bottom, cx).text_xs()),
                    )
                    .child(
                        div()
                            .id(("chart", index))
                            .flex_1()
                            .h(px(150.))
                            .rounded(cx.theme().radius)
                            .border_1()
                            .border_color(cx.theme().border)
                            .bg(cx.theme().background)
                            .when(editable, |plot| plot.cursor_pointer())
                            .child(plot)
                            .test_support(),
                    ),
            )
            .child(
                // the plot keeps its points 10px off its border, the labels have to match
                div()
                    .pl(px(78.))
                    .pr(px(10.))
                    .child(div().relative().h(px(16.)).children(ticks.map(|degrees| {
                        div()
                            .absolute()
                            .left(relative(((degrees - scale.coolest) / span) as f32))
                            .ml(px(-14.))
                            .whitespace_nowrap()
                            .child(ui::muted(format!("{degrees:.0} °C"), cx).text_xs())
                    }))),
            )
            .child(div().pl(px(68.)).child(ui::muted(where_now, cx).text_xs()))
    }

    fn steps_table(&self, index: usize, rule: &RuleDraft, cx: &mut Context<Self>) -> Div {
        let editable = !self.builtin();
        let scale = self.scale(rule);
        let (least_back, most_back) = (self.limits.hysteresis_min, self.limits.hysteresis_max);
        let cell = |id: (&'static str, usize),
                    shown: String,
                    change: Option<Nudge>,
                    cx: &mut Context<Self>| {
            let Some(change) = change else {
                return div().w(px(108.)).text_sm().child(shown).into_any_element();
            };
            let change = std::rc::Rc::new(change);
            let (down, up) = (change.clone(), change);
            stepper(
                ElementId::from((id.0, index * 100 + id.1)),
                shown,
                cx.listener(move |this, _, _, cx| down(this, false, cx)),
                cx.listener(move |this, _, _, cx| up(this, true, cx)),
            )
            .into_any_element()
        };

        let header = h_flex()
            .gap_2()
            .child(ui::muted("From", cx).text_xs().w(px(108.)))
            .child(ui::muted(rule.kind.column(), cx).text_xs().w(px(108.)))
            .child(ui::muted("Lets go below", cx).text_xs().w(px(108.)));

        let rows = rule.steps.iter().enumerate().map(|(at, step)| {
            let from: Option<Nudge> = editable.then(|| {
                Box::new(move |this: &mut Self, up: bool, cx: &mut Context<Self>| {
                    let now = this.rules[index].steps[at].at;
                    this.move_step(index, at, now + if up { 1.0 } else { -1.0 }, cx);
                }) as _
            });
            let nudge_scale = scale.clone();
            let value: Option<Nudge> = editable.then(|| {
                Box::new(move |this: &mut Self, up: bool, cx: &mut Context<Self>| {
                    let now = this.rules[index].steps[at].value;
                    this.set_value(index, at, nudge_scale.nudge(now, up), cx);
                }) as _
            });
            let back: Option<Nudge> = editable.then(|| {
                Box::new(move |this: &mut Self, up: bool, cx: &mut Context<Self>| {
                    let step = &mut this.rules[index].steps[at];
                    // the cell shows the temperature it lets go at, so up means a smaller gap
                    let back =
                        (step.back + if up { -1.0 } else { 1.0 }).clamp(least_back, most_back);
                    if back != step.back {
                        step.back = back;
                        this.edited(cx);
                    }
                }) as _
            });
            h_flex()
                .gap_2()
                .child(cell(("from", at), format!("{:.0} °C", step.at), from, cx))
                .child(cell(("value", at), rule.kind.show(step.value), value, cx))
                .child(cell(
                    ("back", at),
                    format!("{:.0} °C", step.at - step.back),
                    back,
                    cx,
                ))
                .when(editable, |row| {
                    row.child(
                        Button::new(("remove-step", index * 100 + at))
                            .icon(IconName::X)
                            .ghost()
                            .xsmall()
                            .tooltip("Remove this step")
                            .disabled(rule.steps.len() <= 1)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let steps = &mut this.rules[index].steps;
                                if at < steps.len() && steps.len() > 1 {
                                    steps.remove(at);
                                    this.edited(cx);
                                }
                            })),
                    )
                })
        });

        v_flex()
            .flex_none()
            .gap_1()
            .child(header)
            .children(rows.collect::<Vec<_>>())
            .when(
                editable && rule.steps.len() < self.limits.max_steps,
                |table| {
                    table.child(
                        h_flex().pt_1().child(
                            Button::new(("add-step", index))
                                .label("Add a step")
                                .icon(IconName::Plus)
                                .outline()
                                .xsmall()
                                .on_click(
                                    cx.listener(move |this, _, _, cx| this.add_step(index, cx)),
                                ),
                        ),
                    )
                },
            )
    }

    fn poweroff(&self, index: usize, rule: &RuleDraft, cx: &mut Context<Self>) -> Option<Div> {
        let editable = !self.builtin();
        let sensor = self.limits.sensor_label(&rule.sensor);
        if !editable {
            return rule.poweroff_at.map(|at| {
                ui::muted(
                    format!("Powers the laptop off if {sensor} reaches {at:.0} °C."),
                    cx,
                )
            });
        }
        let (least, most) = (self.limits.poweroff_min, self.limits.poweroff_max);
        let control = h_flex()
            .gap_3()
            .children(rule.poweroff_at.map(|at| {
                stepper(
                    ElementId::from(("poweroff-at", index)),
                    format!("{at:.0} °C"),
                    cx.listener(move |this, _, _, cx| {
                        this.rules[index].poweroff_at = Some((at - 1.0).max(least));
                        this.edited(cx);
                    }),
                    cx.listener(move |this, _, _, cx| {
                        this.rules[index].poweroff_at = Some((at + 1.0).min(most));
                        this.edited(cx);
                    }),
                )
            }))
            .child(
                Switch::new(("poweroff", index))
                    .checked(rule.poweroff_at.is_some())
                    .on_click(cx.listener(move |this, on: &bool, _, cx| {
                        this.rules[index].poweroff_at = on.then_some(82.0_f64.clamp(least, most));
                        this.edited(cx);
                    })),
            );
        Some(ui::row("Power off at", None, control, cx))
    }

    fn rule_card(&self, index: usize, rule: &RuleDraft, cx: &mut Context<Self>) -> Div {
        let editable = !self.builtin();
        let head = if editable {
            h_flex()
                .gap_2()
                .child(ui::muted("Sensor", cx))
                .child(
                    Select::new(&rule.sensor_dropdown)
                        .small()
                        .accessibility_label("Sensor")
                        .w(px(190.)),
                )
                .child(ui::muted("Limits", cx))
                .child(
                    Select::new(&rule.kind_dropdown)
                        .small()
                        .accessibility_label("What to limit")
                        .w(px(190.)),
                )
                .child(div().flex_1())
                .child(
                    Button::new(("remove-rule", index))
                        .icon(IconName::Trash)
                        .ghost()
                        .small()
                        .tooltip("Remove this rule")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.remove_rule(index, window, cx)
                        })),
                )
        } else {
            h_flex().child(ui::heading(format!(
                "{}: {}",
                self.limits.sensor_label(&rule.sensor),
                rule.kind.label()
            )))
        };
        ui::card(cx)
            .child(head)
            .child(
                h_flex()
                    .items_start()
                    .gap_4()
                    .child(self.chart(index, rule, cx))
                    .child(self.steps_table(index, rule, cx)),
            )
            .children(self.poweroff(index, rule, cx))
    }

    fn profile_card(&self, cx: &mut Context<Self>) -> Div {
        let builtin = self.builtin();
        let is_active = self.selected == self.active;
        let name = self.selected.clone();
        let mut card = ui::card(cx);
        if let Some(dropdown) = &self.profile_dropdown {
            card = card.child(
                h_flex()
                    .gap_2()
                    .child(
                        Select::new(dropdown)
                            .accessibility_label("Profile")
                            .w(px(240.)),
                    )
                    .child(if builtin {
                        Tag::secondary().outline().child("Built-in, read-only")
                    } else {
                        Tag::info().outline().child("Custom")
                    })
                    .children(is_active.then(|| Tag::success().outline().child("In use")))
                    .child(div().flex_1())
                    .children((!is_active).then(|| {
                        Button::new("use")
                            .label("Use this profile")
                            .outline()
                            .small()
                            .disabled(self.dirty)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let name = name.clone();
                                daemon::call(
                                    this.daemon.as_ref(),
                                    cx,
                                    async move |proxy| proxy.set_thermal_profile(&name).await,
                                    |this, error, cx| {
                                        this.error = error;
                                        cx.notify();
                                    },
                                );
                            }))
                    })),
            );
        }
        card = if builtin {
            let description = self
                .source
                .as_ref()
                .map(|profile| profile.description.clone())
                .unwrap_or_default();
            card.children((!description.is_empty()).then(|| ui::muted(sentence(&description), cx)))
        } else {
            card.child(
                Input::new(&self.description)
                    .small()
                    .aria_label("Description"),
            )
        };
        card.child(
            h_flex()
                .gap_2()
                .child(
                    div().w(px(240.)).child(
                        Input::new(&self.copy_name)
                            .small()
                            .aria_label("Name for the copy"),
                    ),
                )
                .child(
                    Button::new("duplicate")
                        .label("Duplicate")
                        .icon(IconName::Copy)
                        .outline()
                        .small()
                        .on_click(cx.listener(|this, _, _, cx| this.duplicate(cx))),
                )
                .child(div().flex_1())
                .children((!builtin).then(|| {
                    Button::new("delete")
                        .label("Delete")
                        .danger()
                        .outline()
                        .small()
                        .on_click(cx.listener(|this, _, _, cx| this.delete(cx)))
                }))
                .children((!builtin).then(|| {
                    Button::new("save")
                        .label("Save")
                        .primary()
                        .small()
                        .disabled(!self.dirty)
                        .on_click(
                            cx.listener(|this, _, _, cx| this.save_as(this.selected.clone(), cx)),
                        )
                })),
        )
        .children(builtin.then(|| {
            ui::muted(
                "Built-in profiles are read-only. Duplicate one to edit it.",
                cx,
            )
            .text_xs()
        }))
        .children(ui::problem(&self.error, cx))
    }
}

/// [-] value [+], for nudging a number without typing it
fn stepper(
    id: ElementId,
    shown: String,
    down: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
    up: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
) -> Div {
    h_flex()
        .w(px(108.))
        .justify_between()
        .child(
            Button::new(ElementId::NamedChild(
                std::sync::Arc::new(id.clone()),
                "down".into(),
            ))
            .icon(IconName::Minus)
            .ghost()
            .xsmall()
            .on_click(down),
        )
        .child(div().text_sm().child(SharedString::from(shown)))
        .child(
            Button::new(ElementId::NamedChild(std::sync::Arc::new(id), "up".into()))
                .icon(IconName::Plus)
                .ghost()
                .xsmall()
                .on_click(up),
        )
}

fn paint_chart(
    bounds: Bounds<Pixels>,
    scale: &Scale,
    steps: &[Step],
    now: Option<f64>,
    dragging: Option<usize>,
    [line, grid, marker, surface]: [Hsla; 4],
    window: &mut Window,
) {
    // keep the points off the border
    let inner = Bounds {
        origin: bounds.origin + point(px(10.), px(10.)),
        size: size(bounds.size.width - px(20.), bounds.size.height - px(20.)),
    };
    let stroke = |points: &[Point<Pixels>], width: f32, colour: Hsla, window: &mut Window| {
        let mut path = PathBuilder::stroke(px(width));
        let mut points = points.iter();
        if let Some(first) = points.next() {
            path.move_to(*first);
        }
        for next in points {
            path.line_to(*next);
        }
        if let Ok(path) = path.build() {
            window.paint_path(path, colour);
        }
    };

    let mut degrees = (scale.coolest / 20.0).ceil() * 20.0;
    while degrees <= scale.hottest {
        let x = scale.x(inner, degrees);
        stroke(
            &[
                point(x, bounds.origin.y),
                point(x, bounds.origin.y + bounds.size.height),
            ],
            1.0,
            grid,
            window,
        );
        degrees += 20.0;
    }

    let mut curve = vec![point(inner.origin.x, scale.y(inner, scale.idle()))];
    let mut level = scale.idle();
    for step in steps {
        curve.push(point(scale.x(inner, step.at), scale.y(inner, level)));
        level = step.value;
        curve.push(point(scale.x(inner, step.at), scale.y(inner, level)));
    }
    curve.push(point(
        inner.origin.x + inner.size.width,
        scale.y(inner, level),
    ));
    stroke(&curve, 2.0, line, window);

    let dot = |at: Point<Pixels>, radius: f32, fill: Hsla, edge: Hsla, window: &mut Window| {
        window.paint_quad(quad(
            Bounds {
                origin: at - point(px(radius), px(radius)),
                size: size(px(radius * 2.0), px(radius * 2.0)),
            },
            px(radius),
            fill,
            px(2.),
            edge,
            BorderStyle::default(),
        ));
    };
    for (index, step) in steps.iter().enumerate() {
        let at = point(scale.x(inner, step.at), scale.y(inner, step.value));
        if dragging == Some(index) {
            dot(at, 7.0, line, line, window);
        } else {
            dot(at, 5.0, surface, line, window);
        }
    }

    if let Some(now) = now.filter(|now| (scale.coolest..=scale.hottest).contains(now)) {
        let x = scale.x(inner, now);
        stroke(
            &[
                point(x, bounds.origin.y),
                point(x, bounds.origin.y + bounds.size.height),
            ],
            2.0,
            marker,
            window,
        );
        let level = steps
            .iter()
            .rfind(|step| now >= step.at)
            .map_or(scale.idle(), |step| step.value);
        dot(point(x, scale.y(inner, level)), 4.0, marker, marker, window);
    }
}

impl Render for Profiles {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let page = ui::page("Profiles");
        if self.profiles.is_none() {
            return page.child(Alert::info(
                "old",
                "Looking at and editing thermal profiles needs a newer alloyd. Switching \
                 between them on the overview page works with this one.",
            ));
        }
        let rules: Vec<AnyElement> = self
            .rules
            .iter()
            .enumerate()
            .map(|(index, rule)| self.rule_card(index, rule, cx).into_any_element())
            .collect();
        let editable = !self.builtin();
        let empty = rules.is_empty();
        page.child(Alert::info(
            "kernel",
            "Whatever a profile says, the kernel still throttles the GPU at 95 °C and powers \
             the laptop off at 115 °C.",
        ))
        .child(self.profile_card(cx))
        .children(empty.then(|| {
            ui::muted(
                "No rules: nothing is limited and the fans are left to the firmware.",
                cx,
            )
        }))
        .children(rules)
        .children(
            (editable && self.rules.len() < self.limits.max_rules).then(|| {
                h_flex().child(
                    Button::new("add-rule")
                        .label("Add a rule")
                        .icon(IconName::Plus)
                        .outline()
                        .small()
                        .on_click(cx.listener(|this, _, window, cx| this.add_rule(window, cx))),
                )
            }),
        )
    }
}
