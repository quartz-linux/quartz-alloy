use gpui_kit::assets::IconName;
use gpui_kit::component::{ActiveTheme, Icon, Sizable, StyledExt, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{Context, Div, div, px};

use crate::app::Alloy;
use crate::ui;

impl Alloy {
    pub(crate) fn temperatures(&mut self, cx: &mut Context<Self>) -> Div {
        let page = ui::page("Temperatures");
        if self.groups.is_empty() {
            return page.child(ui::muted("No temperature sensors found.", cx));
        }
        page.children(self.groups.iter().map(|group| {
            let name = group.name;
            let open = self.open_groups.contains(name);
            let count = match group.sensors.len() {
                1 => "1 sensor".to_string(),
                many => format!("{many} sensors"),
            };
            ui::card(cx)
                .p_0()
                .gap_0()
                .child(
                    h_flex()
                        .id(name)
                        .px_4()
                        .py_3()
                        .gap_3()
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if !this.open_groups.remove(name) {
                                this.open_groups.insert(name);
                            }
                            cx.notify();
                        }))
                        .child(
                            Icon::new(if open {
                                IconName::ChevronDown
                            } else {
                                IconName::ChevronRight
                            })
                            .small()
                            .text_color(cx.theme().muted_foreground),
                        )
                        .child(div().text_sm().font_semibold().child(name))
                        .child(ui::muted(count, cx).text_xs().flex_1())
                        .child(ui::muted("max", cx).text_xs())
                        .child(reading(group.max).font_semibold()),
                )
                .when(open, |card| {
                    card.child(
                        v_flex()
                            .px_4()
                            .py_2()
                            .border_t_1()
                            .border_color(cx.theme().border)
                            .children(group.sensors.iter().map(|(sensor, temp)| {
                                h_flex()
                                    .py_1()
                                    .pl_7()
                                    .justify_between()
                                    .child(ui::muted(sensor.clone(), cx))
                                    .child(reading(*temp))
                            })),
                    )
                })
        }))
    }
}

/// right-aligned in a fixed width so the column doesn't wobble as digits change
fn reading(temp: f64) -> Div {
    div()
        .w(px(72.))
        .text_sm()
        .text_right()
        .child(format!("{temp:.1} °C"))
}
