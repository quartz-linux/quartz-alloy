//! renders every page offscreen, in light and dark, and writes them as pngs. no window is
//! opened, so it's safe to run on a machine someone is using:
//!
//!     cargo run --features shots --example shots -- /tmp/alloy-shots
//!
//! it talks to the mock daemon unless ALLOY_BUS is set (ALLOY_BUS=system shows the real one).
//! with the mock it then also walks through the controls, clicking and dragging the way a
//! person would, prints what the mock ended up with and saves pictures of those states.
//! ALLOY_SHOTS_HEIGHT makes the window taller than the real one, to see whole pages.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use alloy_manager::app::{Alloy, Page, window_options};
use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::test::{TestEventExt, TestQueryExt, TestWindowExt};
use gpui_kit::{
    AnyWindowHandle, AppContext, Bounds, Entity, HeadlessAppContext, MouseButton, Pixels, Point,
    WindowBounds, point, px, size,
};

#[path = "mock-daemon.rs"]
mod mock;

/// bus replies come from zbus' own thread in real time, so give them a moment and then let
/// gpui catch up. the clock is moved along so the once-a-second poll runs too
fn settle(cx: &mut HeadlessAppContext) {
    for _ in 0..12 {
        std::thread::sleep(Duration::from_millis(40));
        cx.run_until_parked();
    }
    cx.advance_clock(Duration::from_secs(1));
    for _ in 0..6 {
        std::thread::sleep(Duration::from_millis(40));
        cx.run_until_parked();
    }
}

fn main() {
    let out = PathBuf::from(std::env::args().nth(1).unwrap_or_else(|| ".".into()));
    std::fs::create_dir_all(&out).expect("the output folder can be made");

    let mock = if std::env::var_os("ALLOY_BUS").is_none() {
        // nothing else is running yet, so changing the environment is fine
        unsafe { std::env::set_var("ALLOY_BUS", "session") };
        Some(mock::serve().expect("the mock daemon gets on the session bus"))
    } else {
        None
    };

    let mut cx = HeadlessAppContext::with_platform(
        gpui_kit::platform::current_platform(true).text_system(),
        Arc::new(alloy_manager::assets::Assets),
        gpui_kit::platform::current_headless_renderer,
    );
    cx.update(gpui_kit::init);
    cx.allow_parking();

    let height: f32 = std::env::var("ALLOY_SHOTS_HEIGHT")
        .ok()
        .and_then(|height| height.parse().ok())
        .unwrap_or(680.);
    let opening = cx.update(|cx| {
        let mut options = window_options(cx);
        options.window_bounds = Some(WindowBounds::Windowed(Bounds {
            origin: Default::default(),
            size: size(px(940.), px(height)),
        }));
        gpui_kit::open_window(options, cx, |window, cx| {
            cx.new(|cx| Alloy::new(window, cx))
        })
    });
    settle(&mut cx);
    let (window, alloy) = cx
        .foreground_executor()
        .block_on(opening)
        .expect("the window opens");

    let pages = [
        (Page::Overview, "overview"),
        (Page::Temperatures, "temperatures"),
        (Page::Profiles, "profiles"),
        (Page::GlowBar, "glowbar"),
        (Page::About, "about"),
    ];
    let mut shots = Shots {
        cx,
        window,
        alloy,
        out,
    };
    for (mode, theme) in [(ThemeMode::Light, "light"), (ThemeMode::Dark, "dark")] {
        shots.cx.update(|cx| Theme::change(mode, None, cx));
        for (page, name) in pages {
            shots.show(page);
            shots.save(&format!("{name}-{theme}"));
        }
    }
    if mock.is_some() {
        shots.walk();
    } else if std::env::var_os("ALLOY_SHOTS_TOUCH").is_some() {
        shots.touch();
    }
}

struct Shots {
    cx: HeadlessAppContext,
    window: AnyWindowHandle,
    alloy: Entity<Alloy>,
    out: PathBuf,
}

/// reads one of the mock's properties over the bus, the way any other client would
fn property(name: &str) -> String {
    let connection = zbus::blocking::Connection::session().expect("the session bus is there");
    let proxy = zbus::blocking::Proxy::new(
        &connection,
        "org.alloy.Daemon",
        "/org/alloy/Daemon",
        "org.alloy.Daemon1",
    )
    .expect("the mock is on the bus");
    let value: zbus::zvariant::OwnedValue = proxy.get_property(name).expect("the mock has it");
    match String::try_from(value.try_clone().expect("values clone")) {
        Ok(text) => text,
        Err(_) => format!("{value:?}"),
    }
}

impl Shots {
    fn show(&mut self, page: Page) {
        let alloy = self.alloy.clone();
        self.cx
            .update_window(self.window, |_, window, cx| {
                alloy.update(cx, |alloy, cx| alloy.show(page, window, cx));
            })
            .expect("the window is still there");
        settle(&mut self.cx);
    }

    fn save(&mut self, name: &str) {
        let path = self.out.join(format!("{name}.png"));
        self.cx
            .capture_screenshot(self.window)
            .expect("offscreen rendering works here")
            .save(&path)
            .expect("the png can be written");
        println!("{}", path.display());
    }

    fn centre_of(&mut self, label: &str) -> Point<Pixels> {
        self.cx
            .update_window(self.window, |_, window, cx| {
                window.render_frame(cx);
                // an open menu's entries can repeat a label that's also on the page under
                // it. the menu is drawn later, so its entry is the last match
                let matches = window.find_all_by_label(label);
                let found = matches.last().unwrap_or_else(|| {
                    let elements = window.elements();
                    let labels: Vec<_> = elements
                        .iter()
                        .filter_map(|element| element.label())
                        .collect();
                    panic!("nothing is labelled {label}. there's {labels:?}")
                });
                found.bounds().center()
            })
            .expect("the window is still there")
    }

    fn click_at(&mut self, at: Point<Pixels>) {
        self.cx
            .update_window(self.window, |_, window, cx| {
                window.pointer_move(at, None, cx);
                window.pointer_down(at, MouseButton::Left, cx);
                window.pointer_up(at, MouseButton::Left, cx);
            })
            .expect("the window is still there");
        settle(&mut self.cx);
    }

    fn click(&mut self, label: &str) {
        let at = self.centre_of(label);
        self.click_at(at);
    }

    fn drag(&mut self, from: Point<Pixels>, to: Point<Pixels>) {
        self.cx
            .update_window(self.window, |_, window, cx| {
                window.pointer_move(from, None, cx);
                window.pointer_down(from, MouseButton::Left, cx);
                for step in 1..=8 {
                    let along = step as f32 / 8.0;
                    let at = from + point((to.x - from.x) * along, (to.y - from.y) * along);
                    window.pointer_move(at, Some(MouseButton::Left), cx);
                }
                window.pointer_up(to, MouseButton::Left, cx);
            })
            .expect("the window is still there");
        settle(&mut self.cx);
    }

    fn key(&mut self, key: &str) {
        self.cx
            .update_window(self.window, |_, window, cx| window.press(key, cx))
            .expect("the window is still there");
        settle(&mut self.cx);
    }

    /// a short pass over a real alloyd that puts back what it changes: the follow switch
    /// is flipped twice, and the bar gets a mode and is then handed back to the firmware
    fn touch(&mut self) {
        let system = |name: &str| {
            let connection = zbus::blocking::Connection::system().expect("the system bus is there");
            let proxy = zbus::blocking::Proxy::new(
                &connection,
                "org.alloy.Daemon",
                "/org/alloy/Daemon",
                "org.alloy.Daemon1",
            )
            .expect("alloyd is on the bus");
            let value: zbus::zvariant::OwnedValue = proxy.get_property(name).expect("it has it");
            format!("{value:?}")
        };
        self.show(Page::Overview);
        println!("follow before: {}", system("FollowPowerProfile"));
        self.click("Follow the desktop power profile");
        println!("follow after one click: {}", system("FollowPowerProfile"));
        self.click("Follow the desktop power profile");
        println!("follow after two: {}", system("FollowPowerProfile"));

        self.show(Page::GlowBar);
        self.click("Mode");
        self.click("Rainbow");
        println!("mode after picking rainbow: {}", system("GlowBarMode"));
        let speed = self.centre_of("Speed");
        self.drag(
            speed + point(px(-80.), px(0.)),
            speed + point(px(60.), px(0.)),
        );
        println!("config after dragging speed: {}", system("GlowBarConfig"));
        self.save("touch-rainbow");
        self.click("Give the bar back to the firmware");
        println!("mode after handing back: {}", system("GlowBarMode"));
    }

    fn walk(&mut self) {
        self.show(Page::Overview);
        self.click("Performance");
        println!(
            "thermal profile after clicking Performance: {}",
            property("ThermalProfile")
        );
        self.click("Follow the desktop power profile");
        println!(
            "follow after the switch: {}",
            property("FollowPowerProfile")
        );
        self.click("Thermal profile for Power saver");
        self.save("walk-map-menu");
        self.click("Balanced");
        println!(
            "map after picking balanced for power saver: {}",
            property("PowerProfileMap")
        );

        let haptics = self.centre_of("Trackpad haptic strength");
        self.drag(haptics, haptics + point(px(60.), px(0.)));
        println!(
            "trackpad haptics after dragging the slider right: {}",
            property("TouchpadHaptics")
        );
        self.save("walk-haptics");

        self.show(Page::Profiles);
        self.click("Name for the copy");
        self.cx
            .update_window(self.window, |_, window, cx| window.input("quiet-fans", cx))
            .expect("the window is still there");
        self.click("Duplicate");
        println!(
            "profiles after duplicating: {}",
            property("ThermalProfiles")
        );
        self.save("walk-custom-profile");

        // the first rule's first point, found the same way the chart places it
        let chart: Bounds<Pixels> = self
            .cx
            .update_window(self.window, |_, window, cx| {
                window.render_frame(cx);
                window.find(("chart", 0usize)).bounds()
            })
            .expect("the window is still there");
        let detail: serde_json::Value =
            serde_json::from_str(&property("ThermalProfilesDetail")).expect("it's json");
        let rule = detail
            .as_array()
            .and_then(|all| all.iter().find(|profile| profile["name"] == "quiet-fans"))
            .map(|profile| profile["rules"][0].clone())
            .expect("the copy is there");
        println!("first rule before the drag: {rule}");
        let (degrees, duty) = (
            rule["thresholds"][0].as_f64().unwrap_or(0.) as f32,
            rule["fan_duty"][0].as_f64().unwrap_or(0.) as f32,
        );
        let from = chart.origin
            + point(
                px(10.) + (chart.size.width - px(20.)) * ((degrees - 40.) / 65.),
                px(10.) + (chart.size.height - px(20.)) * (1. - duty / 255.),
            );
        self.drag(from, from + point(px(-40.), px(30.)));
        self.save("walk-dragged-point");
        self.click("Save");
        let detail: serde_json::Value =
            serde_json::from_str(&property("ThermalProfilesDetail")).expect("it's json");
        let rule = detail
            .as_array()
            .and_then(|all| all.iter().find(|profile| profile["name"] == "quiet-fans"))
            .map(|profile| profile["rules"][0].clone());
        println!("first rule after dragging its first point and saving: {rule:?}");

        self.show(Page::GlowBar);
        // the colour swatches aren't visible to the test helpers, so aim from their neighbour
        let swatch = self.centre_of("Remove the last colour") + point(px(-56.), px(0.));
        self.click_at(swatch);
        self.save("walk-colour-picker");
        self.key("escape");
        self.click("Mode");
        self.save("walk-mode-menu");
        self.click("Rainbow");
        println!("mode after picking rainbow: {}", property("GlowBarMode"));
        self.save("walk-rainbow");
        let speed = self.centre_of("Speed");
        self.drag(
            speed + point(px(-80.), px(0.)),
            speed + point(px(60.), px(0.)),
        );
        let config: serde_json::Value =
            serde_json::from_str(&property("GlowBarConfig")).expect("it's json");
        println!(
            "rainbow after dragging speed: {}",
            config["modes"]["rainbow"]
        );
        self.click("Give the bar back to the firmware");
        println!("mode after handing back: {}", property("GlowBarMode"));
        self.save("walk-firmware");
    }
}
