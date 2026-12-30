//! the few pieces more than one page uses.

use alloy_common::Rgb;
use gpui_kit::component::color_picker::{ColorPicker, ColorPickerEvent, ColorPickerState};
use gpui_kit::component::searchable_list::SearchableListItem;
use gpui_kit::component::select::{SelectEvent, SelectState};
use gpui_kit::component::slider::{Slider, SliderState};
use gpui_kit::component::{ActiveTheme, IndexPath, Sizable, StyledExt, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, Context, Div, Entity, Hsla, Rgba, SharedString, Subscription, Window, div, px,
};

/// a dropdown entry: what goes to the daemon and what the person reads
#[derive(Clone, Debug, PartialEq)]
pub struct Choice {
    pub value: String,
    pub label: SharedString,
}

impl Choice {
    pub fn new(value: impl Into<String>, label: impl Into<SharedString>) -> Choice {
        Choice {
            value: value.into(),
            label: label.into(),
        }
    }
}

impl SearchableListItem for Choice {
    type Value = String;

    fn title(&self) -> SharedString {
        self.label.clone()
    }

    fn value(&self) -> &String {
        &self.value
    }
}

pub type Dropdown = Entity<SelectState<Vec<Choice>>>;

pub fn dropdown<T: 'static>(
    choices: Vec<Choice>,
    selected: &str,
    window: &mut Window,
    cx: &mut Context<T>,
) -> Dropdown {
    let index = choices
        .iter()
        .position(|choice| choice.value == selected)
        .map(|row| IndexPath::default().row(row));
    cx.new(|cx| SelectState::new(choices, index, window, cx))
}

pub fn hsla(colour: Rgb) -> Hsla {
    Rgba {
        r: colour.0 as f32 / 255.0,
        g: colour.1 as f32 / 255.0,
        b: colour.2 as f32 / 255.0,
        a: 1.0,
    }
    .into()
}

pub fn rgb(colour: Hsla) -> Rgb {
    let rgba = Rgba::from(colour);
    let part = |value: f32| (value.clamp(0.0, 1.0) * 255.0).round() as u8;
    Rgb(part(rgba.r), part(rgba.g), part(rgba.b))
}

pub fn page(title: &'static str) -> Div {
    v_flex()
        .gap_4()
        .child(div().text_xl().font_semibold().child(title))
}

pub fn card(cx: &App) -> Div {
    v_flex()
        .p_4()
        .gap_3()
        .rounded(cx.theme().radius_lg)
        .border_1()
        .border_color(cx.theme().border)
        .bg(cx.theme().group_box)
}

pub fn heading(text: impl Into<SharedString>) -> Div {
    div().text_sm().font_semibold().child(text.into())
}

pub fn muted(text: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .text_sm()
        .text_color(cx.theme().muted_foreground)
        .child(text.into())
}

/// a label with an optional line of explanation on the left, the control on the right
pub fn row(
    label: impl Into<SharedString>,
    about: Option<SharedString>,
    control: impl IntoElement,
    cx: &App,
) -> Div {
    h_flex()
        .gap_4()
        .justify_between()
        .min_h(px(32.))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(div().text_sm().child(label.into()))
                .children(about.map(|about| {
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(about)
                })),
        )
        .child(div().flex_none().child(control))
}

/// a slider with its value next to it. the value has a fixed width so the slider doesn't
/// shift as the digits change
pub fn number(
    name: impl Into<SharedString>,
    slider: &Entity<SliderState>,
    shown: String,
    cx: &App,
) -> Div {
    h_flex()
        .gap_3()
        .child(Slider::new(slider).accessibility_label(name).w(px(200.)))
        .child(
            div()
                .w(px(44.))
                .text_sm()
                .text_right()
                .text_color(cx.theme().muted_foreground)
                .child(shown),
        )
}

/// errors go inline, under the thing that failed
pub fn problem(message: &Option<String>, cx: &App) -> Option<AnyElement> {
    message.as_ref().map(|message| {
        div()
            .text_sm()
            .text_color(cx.theme().danger)
            .child(message.clone())
            .into_any_element()
    })
}

pub fn on_pick<T: 'static>(
    dropdown: &Dropdown,
    window: &Window,
    cx: &mut Context<T>,
    picked: impl Fn(&mut T, String, &mut Window, &mut Context<T>) + 'static,
) -> Subscription {
    cx.subscribe_in(
        dropdown,
        window,
        move |this, _, event: &SelectEvent<Vec<Choice>>, window, cx| {
            if let SelectEvent::Confirm(Some(value)) = event {
                picked(this, value.clone(), window, cx);
            }
        },
    )
}

pub fn colour_picker<T: 'static>(
    colour: Rgb,
    window: &mut Window,
    cx: &mut Context<T>,
    picked: impl Fn(&mut T, Rgb, &mut Window, &mut Context<T>) + 'static,
) -> (Entity<ColorPickerState>, Subscription) {
    let picker = cx.new(|cx| ColorPickerState::new(window, cx).default_value(hsla(colour)));
    let subscription = cx.subscribe_in(
        &picker,
        window,
        move |this, _, event: &ColorPickerEvent, window, cx| {
            if let ColorPickerEvent::Change(Some(colour)) = event {
                picked(this, rgb(*colour), window, cx);
            }
        },
    );
    (picker, subscription)
}

/// colours that look like themselves on an led. the kit's default palette is mostly pastels,
/// which all come out as near-white on the bar
const LED_COLOURS: &[Rgb] = &[
    Rgb(255, 0, 0),
    Rgb(255, 96, 0),
    Rgb(255, 180, 0),
    Rgb(255, 255, 0),
    Rgb(0, 255, 0),
    Rgb(0, 255, 160),
    Rgb(0, 255, 255),
    Rgb(0, 96, 255),
    Rgb(128, 0, 255),
    Rgb(255, 0, 160),
    Rgb(255, 255, 255),
];

/// the small square that opens a colour picker
pub fn swatch(picker: &Entity<ColorPickerState>, name: impl Into<SharedString>) -> ColorPicker {
    ColorPicker::new(picker)
        .small()
        .accessibility_label(name)
        .featured_colors(LED_COLOURS.iter().map(|colour| hsla(*colour)).collect())
}
