//! the window: sidebar, the current page, and the loop that keeps the numbers fresh.

use std::collections::HashSet;
use std::time::Duration;

use futures_lite::StreamExt;
use gpui_kit::assets::IconName;
use gpui_kit::component::alert::Alert;
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::component::sidebar::{Sidebar, SidebarMenu, SidebarMenuItem};
use gpui_kit::component::slider::{SliderEvent, SliderState};
use gpui_kit::component::{ActiveTheme, StyledExt, Theme, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyWindowHandle, App, Bounds, Context, Entity, Task, TitlebarOptions, Window, WindowBounds,
    WindowDecorations, WindowOptions, div, px, size,
};

use crate::daemon::{Daemon, Failure};
use crate::glowbar::GlowBar;
use crate::model::{Props, Status};
use crate::overview::down_text;
use crate::profiles::Profiles;
use crate::sensors;
use crate::ui::{self, Dropdown};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Overview,
    Temperatures,
    Profiles,
    GlowBar,
    About,
}

const PAGES: &[(Page, &str)] = &[
    (Page::Overview, "Overview"),
    (Page::Temperatures, "Temperatures"),
    (Page::Profiles, "Profiles"),
    (Page::GlowBar, "Glow bar"),
    (Page::About, "About"),
];

#[derive(Clone, Debug, PartialEq)]
pub enum Link {
    Connecting,
    Up,
    Down(Failure),
}

/// the profile list, the profile in use and the power profile mapping
pub(crate) type MapSource = (Vec<String>, String, Option<Vec<(String, String)>>);

pub struct Alloy {
    pub(crate) page: Page,
    pub(crate) link: Link,
    pub(crate) daemon: Option<Daemon>,
    pub(crate) props: Props,
    pub(crate) status: Option<Status>,
    pub(crate) error: Option<String>,
    pub(crate) groups: Vec<sensors::Group>,
    pub(crate) open_groups: HashSet<&'static str>,
    /// one dropdown per desktop power profile, picking its thermal profile
    pub(crate) map_rows: Vec<(String, Dropdown)>,
    pub(crate) map_subscriptions: Vec<gpui_kit::Subscription>,
    /// what the dropdowns were last built from, so they're only rebuilt when that changes
    pub(crate) map_built_from: Option<MapSource>,
    pub(crate) profile_dropdown: Option<Dropdown>,
    pub(crate) haptics: Entity<SliderState>,
    pub(crate) haptics_error: Option<String>,
    pub(crate) kernel: String,
    glow: Entity<GlowBar>,
    profiles: Entity<Profiles>,
    poll: Option<Task<()>>,
    _watch: Option<Task<()>>,
    _subscriptions: Vec<gpui_kit::Subscription>,
}

impl Alloy {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let visibility = cx.observe_window_visibility(window, |this, visibility, window, cx| {
            this.set_visible(visibility.is_visible(), window, cx);
        });
        let haptics = cx.new(|_| {
            SliderState::new()
                .min(0.)
                .max(100.)
                .step(1.)
                .default_value(50.)
        });
        let haptics_moved =
            cx.subscribe_in(&haptics, window, |this, _, event: &SliderEvent, _, cx| {
                // sent when the thumb is let go: every call is a saved setting and a write
                // to the pad
                if let SliderEvent::Release(value) = event {
                    this.set_haptics(value.end().round() as u8, cx);
                }
                cx.notify();
            });
        let mut this = Alloy {
            page: Page::Overview,
            link: Link::Connecting,
            daemon: None,
            props: Props::default(),
            status: None,
            error: None,
            groups: Vec::new(),
            open_groups: sensors::GROUPS
                .iter()
                .filter(|(_, open)| *open)
                .map(|(name, _)| *name)
                .collect(),
            map_rows: Vec::new(),
            map_subscriptions: Vec::new(),
            map_built_from: None,
            profile_dropdown: None,
            haptics,
            haptics_error: None,
            kernel: sensors::kernel(),
            glow: cx.new(|cx| GlowBar::new(window, cx)),
            profiles: cx.new(|cx| Profiles::new(window, cx)),
            poll: None,
            _watch: None,
            _subscriptions: vec![visibility, haptics_moved],
        };
        this.connect(window, cx);
        this.set_visible(window.is_visible(), window, cx);
        this
    }

    pub fn show(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        self.page = page;
        self.refresh(window, cx);
        cx.notify();
    }

    fn connect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self._watch = Some(cx.spawn_in(window, async move |this, cx| {
            let daemon = match Daemon::connect().await {
                Ok(daemon) => daemon,
                Err(error) => {
                    let bus = if crate::daemon::on_session_bus() {
                        "session"
                    } else {
                        "system"
                    };
                    this.update(cx, |this, cx| {
                        this.link = Link::Down(Failure::Other(format!(
                            "Couldn't connect to the {bus} bus: {error}"
                        )));
                        cx.notify();
                    })
                    .ok();
                    return;
                }
            };
            let changes = daemon.changes().await;
            let opened = this.update_in(cx, |this, window, cx| {
                this.daemon = Some(daemon);
                this.reload(window, cx);
            });
            let (Ok(mut changes), Ok(())) = (changes, opened) else {
                return;
            };
            // property changes and alloyd starting or stopping. these arrive on their own,
            // so the settings stay right even while the window is hidden and not polling
            while changes.next().await.is_some() {
                if this
                    .update_in(cx, |this, window, cx| this.reload(window, cx))
                    .is_err()
                {
                    break;
                }
            }
        }));
    }

    /// reads the daemon's properties again and hands them to the pages
    fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(daemon) = self.daemon.clone() else {
            return;
        };
        cx.spawn_in(window, async move |this, cx| {
            let props = daemon.props().await;
            this.update_in(cx, |this, window, cx| {
                match props {
                    Ok(props) => {
                        let was_down = this.link != Link::Up;
                        this.link = Link::Up;
                        this.props = props;
                        this.sync_overview(window, cx);
                        let (daemon, props) = (this.daemon.clone(), this.props.clone());
                        this.glow.update(cx, |glow, cx| {
                            glow.set_props(daemon.clone(), &props, window, cx)
                        });
                        this.profiles.update(cx, |profiles, cx| {
                            profiles.set_props(daemon, &props, window, cx)
                        });
                        if was_down {
                            this.refresh(window, cx);
                        }
                    }
                    Err(failure) => {
                        this.link = Link::Down(failure);
                        this.status = None;
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn set_visible(&mut self, visible: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !visible {
            // nothing to draw, so nothing to fetch
            self.poll = None;
            return;
        }
        if self.poll.is_some() {
            return;
        }
        self.poll = Some(cx.spawn_in(window, async move |this, cx| {
            loop {
                let Ok(wait) = this.update_in(cx, |this, window, cx| {
                    this.refresh(window, cx);
                    // the strip on the glow bar page is a picture of a moving thing
                    match this.page {
                        Page::GlowBar => Duration::from_millis(250),
                        _ => Duration::from_secs(1),
                    }
                }) else {
                    break;
                };
                cx.background_executor().timer(wait).await;
            }
        }));
    }

    /// one round of the things that are polled: the daemon's status, and sysfs when the
    /// temperatures page is the one showing
    fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.page == Page::Temperatures {
            let read = cx.background_spawn(async { sensors::read_all() });
            cx.spawn(async move |this, cx| {
                let groups = read.await;
                this.update(cx, |this, cx| {
                    if this.groups != groups {
                        this.groups = groups;
                        cx.notify();
                    }
                })
                .ok();
            })
            .detach();
        }

        let Some(daemon) = self.daemon.clone() else {
            return;
        };
        if self.link != Link::Up {
            self.reload(window, cx);
            return;
        }
        cx.spawn(async move |this, cx| {
            let status = daemon.status().await;
            this.update(cx, |this, cx| {
                match status {
                    Ok(status) => {
                        this.glow
                            .update(cx, |glow, cx| glow.set_status(&status.glow_bar, cx));
                        let temps = status.thermal.as_ref().map(|thermal| thermal.temps.clone());
                        this.profiles.update(cx, |profiles, cx| {
                            profiles.set_temps(temps.unwrap_or_default(), cx)
                        });
                        this.status = Some(status);
                    }
                    Err(Failure::NotRunning) => {
                        this.link = Link::Down(Failure::NotRunning);
                        this.status = None;
                    }
                    Err(failure) => this.error = Some(failure.to_string()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let icon = |page| match page {
            Page::Overview => IconName::Gauge,
            Page::Temperatures => IconName::Thermometer,
            Page::Profiles => IconName::Fan,
            Page::GlowBar => IconName::Lightbulb,
            Page::About => IconName::Info,
        };
        let (dot, state) = match &self.link {
            Link::Connecting => (cx.theme().muted_foreground, "Connecting"),
            Link::Up => (cx.theme().success, "alloyd is running"),
            Link::Down(_) => (cx.theme().danger, "alloyd isn't running"),
        };
        Sidebar::new("pages")
            .collapsible(false)
            .w(px(200.))
            .header(
                div()
                    .px_2()
                    .py_1()
                    .text_base()
                    .font_semibold()
                    .child("Alloy"),
            )
            .child(
                SidebarMenu::new().children(PAGES.iter().map(|(page, label)| {
                    let page = *page;
                    SidebarMenuItem::new(*label)
                        .icon(icon(page))
                        .active(self.page == page)
                        .on_click(
                            cx.listener(move |this, _, window, cx| this.show(page, window, cx)),
                        )
                })),
            )
            .footer(
                h_flex()
                    .px_2()
                    .gap_2()
                    .child(div().size(px(8.)).rounded_full().bg(dot))
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(state),
                    ),
            )
    }
}

impl Render for Alloy {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let page = match self.page {
            Page::Overview => self.overview(window, cx).into_any_element(),
            Page::Temperatures => self.temperatures(cx).into_any_element(),
            // these two are all settings, there's nothing to show without the daemon
            Page::Profiles | Page::GlowBar if self.link != Link::Up => {
                let title = PAGES.iter().find(|(page, _)| *page == self.page).unwrap().1;
                let trouble = match &self.link {
                    Link::Down(failure) => Some(Alert::error("down", down_text(failure))),
                    _ => None,
                };
                ui::page(title).children(trouble).into_any_element()
            }
            Page::Profiles => self.profiles.clone().into_any_element(),
            Page::GlowBar => self.glow.clone().into_any_element(),
            Page::About => self.about(cx).into_any_element(),
        };
        h_flex()
            .size_full()
            .items_start()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(self.sidebar(cx))
            .child(
                div().flex_1().h_full().min_w_0().child(
                    v_flex()
                        .id("page")
                        .size_full()
                        .overflow_y_scrollbar()
                        .child(div().w_full().max_w(px(760.)).p_6().child(page)),
                ),
            )
    }
}

pub fn window_options(cx: &App) -> WindowOptions {
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
            None,
            size(px(940.), px(680.)),
            cx,
        ))),
        window_min_size: Some(size(px(760.), px(480.))),
        titlebar: Some(TitlebarOptions {
            title: Some("Alloy".into()),
            ..Default::default()
        }),
        // matches the desktop file's name, which is how the compositor finds the icon
        app_id: Some("alloy-manager".into()),
        // let kwin draw the title bar so it looks like every other window
        window_decorations: Some(WindowDecorations::Server),
        ..Default::default()
    }
}

pub fn open(
    options: WindowOptions,
    cx: &mut App,
) -> Task<gpui_kit::Result<(AnyWindowHandle, Entity<Alloy>)>> {
    gpui_kit::open_window(options, cx, |window, cx| {
        Theme::sync_system_appearance(Some(window), cx);
        window
            .observe_window_appearance(|window, cx| Theme::sync_system_appearance(Some(window), cx))
            .detach();
        cx.new(|cx| Alloy::new(window, cx))
    })
}

pub fn run() {
    gpui_kit::application()
        .with_assets(crate::assets::Assets)
        .run(|cx| {
            gpui_kit::init(cx);
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();
            open(window_options(cx), cx).detach_and_log_err(cx);
        });
}
