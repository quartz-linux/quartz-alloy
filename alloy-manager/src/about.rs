use gpui_kit::component::alert::Alert;
use gpui_kit::component::h_flex;
use gpui_kit::prelude::*;
use gpui_kit::{Context, Div, div, px};

use crate::app::{Alloy, Link};
use crate::overview::down_text;
use crate::{daemon, ui};

impl Alloy {
    pub(crate) fn about(&mut self, cx: &mut Context<Self>) -> Div {
        let (state, trouble) = match &self.link {
            Link::Connecting => ("Connecting".to_string(), None),
            Link::Up => ("Running".to_string(), None),
            Link::Down(failure) => ("Not reachable".to_string(), Some(down_text(failure))),
        };
        let up = self.link == Link::Up;
        let version = match (&self.props.version, up) {
            (Some(version), true) => version.clone(),
            (None, true) => "Not reported".to_string(),
            (_, false) => "Unknown".to_string(),
        };
        let bar = match (&self.props.glow, up) {
            (Some(glow), true) => format!("{} segments", glow.segments),
            (None, true) => "No modes (older alloyd)".to_string(),
            (_, false) => "Unknown".to_string(),
        };
        let bus = if daemon::on_session_bus() {
            "Session bus (ALLOY_BUS=session)"
        } else {
            "System bus"
        };
        let line = |label: &'static str, value: String| {
            h_flex()
                .gap_4()
                .child(ui::muted(label, cx).w(px(140.)).flex_none())
                .child(div().text_sm().child(value))
        };

        ui::page("About")
            .children(trouble.map(|trouble| Alert::error("down", trouble)))
            .child(
                ui::card(cx)
                    .child(line("alloyd", state))
                    .child(line("alloyd version", version))
                    .child(line("Reached over", bus.to_string()))
                    .child(line("Glow bar", bar)),
            )
            .child(
                ui::card(cx)
                    .child(line("Alloy version", env!("CARGO_PKG_VERSION").to_string()))
                    .child(line("Made by", "Quartz Linux by Charlie Hamazato (chardidathing)".to_string()))
                    .child(line("Licence", "GPL-3.0-or-later".to_string()))
                    .child(line("Kernel", self.kernel.clone())),
            )
    }
}
