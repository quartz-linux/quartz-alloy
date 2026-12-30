//! alloyd: one root service in front of the googlebook's own controls.
//!
//! it puts the thermal profiles, the glow bar and a status readout on the
//! system bus, so a normal user at the laptop can use them without sudo,
//! group tricks or pkexec. alloyctl and the alloy manager are its clients.
//!
//! it doesn't do the throttling itself. quartz-thermal still does, this
//! service picks its profile.

mod bar;
mod modes;
mod overlays;
mod thermal;
mod touchpad;

use std::collections::BTreeMap;
use std::fs;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use alloy_common::{Rgb, BUS_NAME, PATH};
use futures_util::StreamExt;
use serde_json::{json, Value};
use tokio::sync::mpsc;
use zbus::message::Header;
use zbus::object_server::{InterfaceRef, SignalEmitter};
use zbus::zvariant::{OwnedObjectPath, OwnedValue};
use zbus::{fdo, interface, Connection};

use bar::Bar;
use thermal::Thermal;
use touchpad::Touchpad;

const CONFIG_PATHS: &[&str] = &["/etc/alloyd.toml", "/usr/share/alloyd/alloyd.toml"];
const STATE_FILE: &str = "/var/lib/alloyd/state.json";
const THERMAL_STATUS_FILE: &str = "/run/quartz-thermal/status.json";
const SPEAKER_STATE_FILE: &str = "/run/quartz-vi-feedback/state";

const PPD_NAME: &str = "org.freedesktop.UPower.PowerProfiles";
const PPD_PATH: &str = "/org/freedesktop/UPower/PowerProfiles";
const LOGIN_NAME: &str = "org.freedesktop.login1";
const LOGIN_PATH: &str = "/org/freedesktop/login1";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";

#[derive(Debug, zbus::DBusError)]
#[zbus(prefix = "org.alloy.Daemon1")]
enum Error {
    #[zbus(error)]
    ZBus(zbus::Error),
    Error(String),
}

impl From<String> for Error {
    fn from(message: String) -> Error {
        Error::Error(message)
    }
}

type Map = BTreeMap<String, String>;

struct Settings {
    follow: bool,
    /// the user's choices, laid over the table in alloyd.toml
    map: Map,
}

/// property values as last sent out, to tell what changed
#[derive(Default)]
struct Announced {
    thermal_profile: String,
    thermal_profiles: Vec<String>,
    thermal_detail: String,
    mode: String,
    brightness: u32,
    config: String,
    wants_audio: bool,
    haptics: u8,
    haptics_available: bool,
}

struct Core {
    bar: Arc<Bar>,
    touchpad: Touchpad,
    default_map: Map,
    settings: Mutex<Settings>,
    announced: Mutex<Announced>,
    /// the bus name of the session agent that last reported in
    agent: Mutex<Option<String>>,
    /// who was last let through to send audio levels, and when
    audio_from: Mutex<Option<(String, Instant)>>,
}

impl Core {
    fn map(&self) -> Map {
        let mut map = self.default_map.clone();
        map.extend(self.settings.lock().unwrap().map.clone());
        map
    }

    fn save(&self) {
        let state = {
            let settings = self.settings.lock().unwrap();
            json!({"follow_power_profile": settings.follow, "power_profile_map": settings.map,
                   "glow_bar": self.bar.saved(), "touchpad": self.touchpad.saved()})
        };
        let text = serde_json::to_string_pretty(&state).unwrap_or_default() + "\n";
        if let Err(e) = thermal::write_atomic(STATE_FILE, &text) {
            eprintln!("can't save {STATE_FILE}: {e}");
        }
    }
}

async fn call<B, R>(
    conn: &Connection,
    name: &str,
    path: &str,
    iface: &str,
    method: &str,
    body: &B,
) -> zbus::Result<R>
where
    B: serde::Serialize + zbus::zvariant::DynamicType,
    R: serde::de::DeserializeOwned + zbus::zvariant::Type,
{
    let reply = conn
        .call_method(Some(name), path, Some(iface), method, body)
        .await?;
    reply.body().deserialize()
}

async fn property(
    conn: &Connection,
    name: &str,
    path: &str,
    iface: &str,
    property: &str,
) -> zbus::Result<OwnedValue> {
    call(conn, name, path, PROPERTIES, "Get", &(iface, property)).await
}

/// who may change things: root, and anyone with an active local session.
/// the bus policy lets every user reach us, so a remote login or a system
/// account can read but not change. gives back the caller's bus name.
async fn authorise(conn: &Connection, header: &Header<'_>) -> Result<String, Error> {
    const DBUS: &str = "org.freedesktop.DBus";
    const SESSION: &str = "org.freedesktop.login1.Session";
    let refused =
        || Error::Error("only someone logged in at the laptop can change this".to_string());

    let sender = header.sender().ok_or_else(refused)?.to_string();
    let uid: u32 = call(
        conn,
        DBUS,
        "/org/freedesktop/DBus",
        DBUS,
        "GetConnectionUnixUser",
        &(sender.as_str(),),
    )
    .await?;
    if uid == 0 {
        return Ok(sender);
    }
    let sessions: Vec<(String, u32, String, String, OwnedObjectPath)> = call(
        conn,
        LOGIN_NAME,
        LOGIN_PATH,
        "org.freedesktop.login1.Manager",
        "ListSessions",
        &(),
    )
    .await?;
    for (_, session_uid, _, _, path) in sessions {
        if session_uid != uid {
            continue;
        }
        let get = |name: &'static str| property(conn, LOGIN_NAME, path.as_str(), SESSION, name);
        let active = bool::try_from(get("Active").await?).unwrap_or(false);
        let remote = bool::try_from(get("Remote").await?).unwrap_or(true);
        let class = String::try_from(get("Class").await?).unwrap_or_default();
        if active && !remote && class == "user" {
            return Ok(sender);
        }
    }
    Err(refused())
}

async fn power_profile(conn: &Connection) -> Option<String> {
    let value = property(conn, PPD_NAME, PPD_PATH, PPD_NAME, "ActiveProfile")
        .await
        .ok()?;
    String::try_from(value).ok()
}

struct Daemon {
    core: Arc<Core>,
}

impl Daemon {
    /// sends PropertiesChanged for whatever thermal properties moved
    async fn sync_thermal(&self, emitter: &SignalEmitter<'_>) {
        let thermal = Thermal::load();
        let (profile, profiles, detail) = (
            thermal.current(),
            thermal.names(),
            thermal.detail().to_string(),
        );
        let (profile_moved, profiles_moved, detail_moved) = {
            let mut announced = self.core.announced.lock().unwrap();
            let moved = (
                announced.thermal_profile != profile,
                announced.thermal_profiles != profiles,
                announced.thermal_detail != detail,
            );
            announced.thermal_profile = profile;
            announced.thermal_profiles = profiles;
            announced.thermal_detail = detail;
            moved
        };
        if profile_moved {
            let _ = self.thermal_profile_changed(emitter).await;
        }
        if profiles_moved {
            let _ = self.thermal_profiles_changed(emitter).await;
        }
        if detail_moved {
            let _ = self.thermal_profiles_detail_changed(emitter).await;
        }
    }

    /// the same for the glow bar
    async fn sync_bar(&self, emitter: &SignalEmitter<'_>) {
        let bar = &self.core.bar;
        let (mode, brightness, config, wants_audio) = (
            bar.mode(),
            bar.brightness(),
            bar.config().to_string(),
            bar.wants_audio(),
        );
        let moved = {
            let mut announced = self.core.announced.lock().unwrap();
            let moved = (
                announced.mode != mode,
                announced.brightness != brightness,
                announced.config != config,
                announced.wants_audio != wants_audio,
            );
            announced.mode = mode;
            announced.brightness = brightness;
            announced.config = config;
            announced.wants_audio = wants_audio;
            moved
        };
        if moved.0 {
            let _ = self.glow_bar_mode_changed(emitter).await;
        }
        if moved.1 {
            let _ = self.glow_bar_brightness_changed(emitter).await;
        }
        if moved.2 {
            let _ = self.glow_bar_config_changed(emitter).await;
        }
        if moved.3 {
            let _ = self.glow_bar_wants_audio_changed(emitter).await;
        }
    }

    /// a saved glow bar change: write the state file and tell the clients
    async fn bar_changed(&self, emitter: &SignalEmitter<'_>) {
        self.core.save();
        self.sync_bar(emitter).await;
    }

    /// and for the touchpad
    async fn sync_touchpad(&self, emitter: &SignalEmitter<'_>) {
        let touchpad = &self.core.touchpad;
        let (haptics, available) = (touchpad.strength(), touchpad.available());
        let moved = {
            let mut announced = self.core.announced.lock().unwrap();
            let moved = (
                announced.haptics != haptics,
                announced.haptics_available != available,
            );
            announced.haptics = haptics;
            announced.haptics_available = available;
            moved
        };
        if moved.0 {
            let _ = self.touchpad_haptics_changed(emitter).await;
        }
        if moved.1 {
            let _ = self.touchpad_haptics_available_changed(emitter).await;
        }
    }

    /// when following, picks the thermal profile the map has for `active`
    async fn follow(&self, active: Option<String>, emitter: &SignalEmitter<'_>) {
        if !self.core.settings.lock().unwrap().follow {
            return;
        }
        let Some(name) = active.and_then(|active| self.core.map().remove(&active)) else {
            return;
        };
        // a name that's gone from the thermal config just doesn't switch anything
        if Thermal::load().set(&name).is_ok() {
            self.sync_thermal(emitter).await;
        }
    }

    /// remembers which agent is talking, and forgets what it told us once it leaves the bus
    fn seen_agent(&self, conn: &Connection, sender: String) {
        {
            let mut agent = self.core.agent.lock().unwrap();
            if agent.as_ref() == Some(&sender) {
                return;
            }
            *agent = Some(sender.clone());
        }
        let (conn, core) = (conn.clone(), self.core.clone());
        tokio::spawn(async move {
            let Ok(dbus) = fdo::DBusProxy::new(&conn).await else {
                return;
            };
            let Ok(mut owners) = dbus
                .receive_name_owner_changed_with_args(&[(0, sender.as_str())])
                .await
            else {
                return;
            };
            while let Some(signal) = owners.next().await {
                if signal.args().is_ok_and(|args| args.new_owner().is_none()) {
                    break;
                }
            }
            {
                let mut agent = core.agent.lock().unwrap();
                if agent.as_ref() != Some(&sender) {
                    return;
                }
                *agent = None;
            }
            core.bar.agent_gone();
            if let Ok(iface) = conn.object_server().interface::<_, Daemon>(PATH).await {
                iface.get().await.sync_bar(iface.signal_emitter()).await;
            }
        });
    }

    async fn status(&self, conn: &Connection) -> Value {
        let thermal = Thermal::load();
        let read = |path: &str| fs::read_to_string(path).map(|text| text.trim().to_string());
        let mut out = json!({
            "thermal_profile": thermal.current(),
            "power_profile": power_profile(conn).await,
            "follow_power_profile": self.core.settings.lock().unwrap().follow,
            "power_profile_map": self.core.map(),
            "glow_bar": self.core.bar.status(),
            "touchpad": self.core.touchpad.status(),
        });
        out["thermal"] = read(THERMAL_STATUS_FILE)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or(Value::Null);

        let mut fans = Vec::new();
        for hwmon in sorted_dir("/sys/class/hwmon") {
            for name in sorted_dir(&hwmon) {
                if name
                    .rsplit('/')
                    .next()
                    .is_some_and(|n| n.starts_with("fan") && n.ends_with("_input"))
                {
                    if let Some(rpm) = read(&name).ok().and_then(|text| text.parse::<u64>().ok()) {
                        fans.push(rpm);
                    }
                }
            }
        }
        out["fans_rpm"] = json!(fans);

        out["speakers"] = match read(SPEAKER_STATE_FILE) {
            Ok(text) => {
                let pairs = text.lines().filter_map(|line| line.split_once('='));
                json!(pairs.collect::<BTreeMap<_, _>>())
            }
            Err(_) => Value::Null,
        };

        for supply in sorted_dir("/sys/class/power_supply") {
            if read(&format!("{supply}/type")).ok().as_deref() != Some("Battery") {
                continue;
            }
            let number = |name: &str| read(&format!("{supply}/{name}")).ok()?.parse::<i64>().ok();
            if let (Some(percent), Some(power), Ok(status)) = (
                number("capacity"),
                number("power_now"),
                read(&format!("{supply}/status")),
            ) {
                out["battery"] = json!({"percent": percent, "status": status, "watts": power.abs() as f64 / 1e6});
            }
        }
        out
    }
}

fn sorted_dir(dir: &str) -> Vec<String> {
    let mut paths: Vec<String> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| entry.path().to_str().map(str::to_string))
        .collect();
    paths.sort();
    paths
}

#[interface(name = "org.alloy.Daemon1")]
impl Daemon {
    #[zbus(property)]
    fn thermal_profile(&self) -> String {
        Thermal::load().current()
    }

    #[zbus(property)]
    fn thermal_profiles(&self) -> Vec<String> {
        Thermal::load().names()
    }

    #[zbus(property)]
    fn thermal_profiles_detail(&self) -> String {
        Thermal::load().detail().to_string()
    }

    #[zbus(property)]
    fn thermal_limits(&self) -> String {
        Thermal::load().limits().json().to_string()
    }

    #[zbus(property)]
    fn follow_power_profile(&self) -> bool {
        self.core.settings.lock().unwrap().follow
    }

    #[zbus(property)]
    fn power_profile_map(&self) -> String {
        json!(self.core.map()).to_string()
    }

    #[zbus(property)]
    fn glow_bar_segments(&self) -> u32 {
        self.core.bar.segments()
    }

    #[zbus(property)]
    fn glow_bar_brightness(&self) -> u32 {
        self.core.bar.brightness()
    }

    #[zbus(property)]
    fn glow_bar_mode(&self) -> String {
        self.core.bar.mode()
    }

    #[zbus(property)]
    fn glow_bar_modes(&self) -> String {
        modes::describe().to_string()
    }

    #[zbus(property)]
    fn glow_bar_config(&self) -> String {
        self.core.bar.config().to_string()
    }

    /// true while the bar is in a mode that listens to sound. the session
    /// agent only records while this is set.
    #[zbus(property)]
    fn glow_bar_wants_audio(&self) -> bool {
        self.core.bar.wants_audio()
    }

    /// how hard the touchpad clicks, 0 to 100
    #[zbus(property)]
    fn touchpad_haptics(&self) -> u8 {
        self.core.touchpad.strength()
    }

    /// false on a machine without the googlebook's pad, or before it has answered
    #[zbus(property)]
    fn touchpad_haptics_available(&self) -> bool {
        self.core.touchpad.available()
    }

    async fn set_thermal_profile(
        &self,
        name: &str,
        #[zbus(connection)] conn: &Connection,
        #[zbus(header)] header: Header<'_>,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> Result<(), Error> {
        authorise(conn, &header).await?;
        Thermal::load().set(name)?;
        self.sync_thermal(&emitter).await;
        Ok(())
    }

    async fn set_follow_power_profile(
        &self,
        follow: bool,
        #[zbus(connection)] conn: &Connection,
        #[zbus(header)] header: Header<'_>,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> Result<(), Error> {
        authorise(conn, &header).await?;
        self.core.settings.lock().unwrap().follow = follow;
        self.core.save();
        self.follow_power_profile_changed(&emitter).await?;
        self.follow(power_profile(conn).await, &emitter).await;
        Ok(())
    }

    async fn set_power_profile_map(
        &self,
        json: &str,
        #[zbus(connection)] conn: &Connection,
        #[zbus(header)] header: Header<'_>,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> Result<(), Error> {
        authorise(conn, &header).await?;
        let changes: Map = serde_json::from_str(json).map_err(|_| {
            "the map is a json object of power profile to thermal profile, like {\"balanced\": \"stock\"}".to_string()
        })?;
        // the desktop's three, plus whatever else alloyd.toml names
        let mut known: Vec<String> = self.core.map().into_keys().collect();
        known.extend(["power-saver", "balanced", "performance"].map(String::from));
        let profiles = Thermal::load().names();
        for (power, thermal) in &changes {
            if !known.contains(power) {
                return Err(format!(
                    "no power profile called {power}, there's {}",
                    known[known.len() - 3..].join(", ")
                )
                .into());
            }
            if !profiles.contains(thermal) {
                return Err(format!("no thermal profile called {thermal}").into());
            }
        }
        {
            let mut settings = self.core.settings.lock().unwrap();
            settings.map.extend(changes);
            // a choice that's the same as alloyd.toml's isn't worth remembering
            settings
                .map
                .retain(|power, thermal| self.core.default_map.get(power) != Some(thermal));
        }
        self.core.save();
        self.power_profile_map_changed(&emitter).await?;
        self.follow(power_profile(conn).await, &emitter).await;
        Ok(())
    }

    async fn set_custom_thermal_profile(
        &self,
        name: &str,
        json: &str,
        #[zbus(connection)] conn: &Connection,
        #[zbus(header)] header: Header<'_>,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> Result<(), Error> {
        authorise(conn, &header).await?;
        Thermal::load().save_custom(name, json)?;
        self.sync_thermal(&emitter).await;
        Ok(())
    }

    async fn delete_custom_thermal_profile(
        &self,
        name: &str,
        #[zbus(connection)] conn: &Connection,
        #[zbus(header)] header: Header<'_>,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> Result<(), Error> {
        authorise(conn, &header).await?;
        Thermal::load().delete_custom(name)?;
        // slots that pointed at it go back to what alloyd.toml says
        let dropped = {
            let mut settings = self.core.settings.lock().unwrap();
            let before = settings.map.len();
            settings.map.retain(|_, thermal| thermal != name);
            settings.map.len() != before
        };
        if dropped {
            self.core.save();
            self.power_profile_map_changed(&emitter).await?;
        }
        self.sync_thermal(&emitter).await;
        self.follow(power_profile(conn).await, &emitter).await;
        Ok(())
    }

    /// an empty params string keeps the mode's saved settings, and settings left out keep their value
    async fn set_glow_bar_mode(
        &self,
        mode: &str,
        params_json: &str,
        #[zbus(connection)] conn: &Connection,
        #[zbus(header)] header: Header<'_>,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> Result<(), Error> {
        authorise(conn, &header).await?;
        self.core.bar.set_mode(mode, params_json)?;
        self.bar_changed(&emitter).await;
        Ok(())
    }

    async fn set_glow_bar_brightness(
        &self,
        brightness: u32,
        #[zbus(connection)] conn: &Connection,
        #[zbus(header)] header: Header<'_>,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> Result<(), Error> {
        authorise(conn, &header).await?;
        self.core.bar.set_brightness(brightness)?;
        self.bar_changed(&emitter).await;
        Ok(())
    }

    /// segment -1 is the whole bar. switches to the static mode.
    // the arguments are the bus signature plus what zbus hands in
    #[allow(clippy::too_many_arguments)]
    async fn set_glow_bar_colour(
        &self,
        segment: i32,
        red: u8,
        green: u8,
        blue: u8,
        #[zbus(connection)] conn: &Connection,
        #[zbus(header)] header: Header<'_>,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> Result<(), Error> {
        authorise(conn, &header).await?;
        self.core.bar.set_colour(segment, Rgb(red, green, blue))?;
        self.bar_changed(&emitter).await;
        Ok(())
    }

    async fn set_glow_bar_auto(
        &self,
        #[zbus(connection)] conn: &Connection,
        #[zbus(header)] header: Header<'_>,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> Result<(), Error> {
        authorise(conn, &header).await?;
        self.core.bar.set_mode("auto", "")?;
        self.bar_changed(&emitter).await;
        Ok(())
    }

    async fn set_glow_bar_overlays(
        &self,
        json: &str,
        #[zbus(connection)] conn: &Connection,
        #[zbus(header)] header: Header<'_>,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> Result<(), Error> {
        authorise(conn, &header).await?;
        self.core.bar.set_overlays(json)?;
        self.bar_changed(&emitter).await;
        Ok(())
    }

    /// shows a mode for some seconds without saving it, then goes back
    async fn preview_glow_bar(
        &self,
        mode: &str,
        params_json: &str,
        seconds: u32,
        #[zbus(connection)] conn: &Connection,
        #[zbus(header)] header: Header<'_>,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> Result<(), Error> {
        authorise(conn, &header).await?;
        let length = self.core.bar.preview(mode, params_json, seconds)?;
        self.sync_bar(&emitter).await;
        // the bar ends the preview by itself. this is for GlowBarWantsAudio,
        // which may drop when it does.
        let conn = conn.clone();
        tokio::spawn(async move {
            tokio::time::sleep(length + Duration::from_millis(50)).await;
            if let Ok(iface) = conn.object_server().interface::<_, Daemon>(PATH).await {
                iface.get().await.sync_bar(iface.signal_emitter()).await;
            }
        });
        Ok(())
    }

    async fn set_touchpad_haptics(
        &self,
        strength: u8,
        #[zbus(connection)] conn: &Connection,
        #[zbus(header)] header: Header<'_>,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> Result<(), Error> {
        authorise(conn, &header).await?;
        self.core.touchpad.set(strength)?;
        self.core.save();
        self.sync_touchpad(&emitter).await;
        Ok(())
    }

    /// forgets the notifications the pending lights are on for
    async fn clear_pending_notifications(
        &self,
        #[zbus(connection)] conn: &Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<(), Error> {
        authorise(conn, &header).await?;
        Ok(self.core.bar.clear_pending()?)
    }

    /// everything at once, as json
    async fn get_status(&self, #[zbus(connection)] conn: &Connection) -> String {
        self.status(conn).await.to_string()
    }

    /// from the session agent: a notification just arrived
    async fn agent_notification(
        &self,
        _app: &str,
        urgency: u32,
        #[zbus(connection)] conn: &Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<(), Error> {
        let sender = authorise(conn, &header).await?;
        self.seen_agent(conn, sender);
        // no bar is no reason to fail the agent
        let _ = self.core.bar.notification(urgency);
        Ok(())
    }

    /// from the session agent: every notification that's still waiting,
    /// as [{"id": 5, "app": "Mail", "urgency": 1, "expired": false}, ...]
    async fn agent_pending(
        &self,
        json: &str,
        #[zbus(connection)] conn: &Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<(), Error> {
        let sender = authorise(conn, &header).await?;
        self.seen_agent(conn, sender);
        if self.core.bar.segments() > 0 {
            self.core.bar.set_pending(json)?;
        }
        Ok(())
    }

    /// from the session agent: how loud it is right now. the first byte is
    /// the overall level, up to four more are bands from low to high.
    async fn agent_audio_levels(
        &self,
        levels: Vec<u8>,
        #[zbus(connection)] conn: &Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<(), Error> {
        // these come 30 times a second, too often to ask logind every time
        let sender = header
            .sender()
            .map(|name| name.to_string())
            .unwrap_or_default();
        let recent = |from: &(String, Instant)| {
            from.0 == sender && from.1.elapsed() < Duration::from_secs(5)
        };
        if !self
            .core
            .audio_from
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(recent)
        {
            authorise(conn, &header).await?;
            *self.core.audio_from.lock().unwrap() = Some((sender, Instant::now()));
        }
        self.core.bar.audio_levels(&levels);
        Ok(())
    }
}

/// tells `changed` whenever a file in quartz-thermal's state directory is replaced
fn watch_thermal_files(changed: mpsc::UnboundedSender<()>) {
    let _ = fs::create_dir_all(thermal::STATE_DIR);
    let dir = std::ffi::CString::new(thermal::STATE_DIR).unwrap();
    let mask = libc::IN_CLOSE_WRITE | libc::IN_MOVED_TO | libc::IN_MOVED_FROM | libc::IN_DELETE;
    // safety: plain syscalls on a descriptor this function owns
    let fd = unsafe {
        let fd = libc::inotify_init1(libc::IN_CLOEXEC);
        if fd < 0 || libc::inotify_add_watch(fd, dir.as_ptr(), mask) < 0 {
            eprintln!(
                "can't watch {}: {}",
                thermal::STATE_DIR,
                std::io::Error::last_os_error()
            );
            return;
        }
        fd
    };
    std::thread::spawn(move || {
        let mut events = [0u8; 4096];
        // safety: reads into a buffer of the stated size
        while unsafe { libc::read(fd, events.as_mut_ptr().cast(), events.len()) } > 0 {
            if changed.send(()).is_err() {
                break;
            }
        }
    });
}

async fn thermal_task(iface: InterfaceRef<Daemon>) {
    let (changed, mut changes) = mpsc::unbounded_channel();
    watch_thermal_files(changed);
    while changes.recv().await.is_some() {
        // a replace is a few events in a row, one look afterwards covers them
        tokio::time::sleep(Duration::from_millis(100)).await;
        while changes.try_recv().is_ok() {}
        iface.get().await.sync_thermal(iface.signal_emitter()).await;
    }
}

/// follows the desktop's power profile switch
async fn power_profile_task(conn: Connection, iface: InterfaceRef<Daemon>) -> zbus::Result<()> {
    let properties = fdo::PropertiesProxy::builder(&conn)
        .destination(PPD_NAME)?
        .path(PPD_PATH)?
        .build()
        .await?;
    let mut changes = properties.receive_properties_changed().await?;
    let dbus = fdo::DBusProxy::new(&conn).await?;
    let mut owners = dbus
        .receive_name_owner_changed_with_args(&[(0, PPD_NAME)])
        .await?;

    let daemon = iface.get().await;
    daemon
        .follow(power_profile(&conn).await, iface.signal_emitter())
        .await;
    drop(daemon);
    loop {
        let active = tokio::select! {
            Some(signal) = changes.next() => {
                let args = signal.args()?;
                args.changed_properties().get("ActiveProfile")
                    .and_then(|value| value.downcast_ref::<&str>().ok())
                    .map(str::to_string)
            }
            Some(signal) = owners.next() => {
                // it just started, or restarted
                if signal.args()?.new_owner().is_some() { power_profile(&conn).await } else { None }
            }
            else => return Ok(()),
        };
        iface
            .get()
            .await
            .follow(active, iface.signal_emitter())
            .await;
    }
}

/// puts the saved haptic strength on the touchpad, or learns the pad's own.
/// the pad can take a moment to answer: at boot its driver may load after
/// us, and after a resume its bus may not be awake yet.
async fn touchpad_task(iface: InterfaceRef<Daemon>, tries: u32) {
    for attempt in 0..tries {
        if attempt > 0 {
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        let daemon = iface.get().await;
        if daemon.core.touchpad.apply() {
            daemon.sync_touchpad(iface.signal_emitter()).await;
            return;
        }
    }
}

/// the ec may come back from suspend with its own idea of the bar, and
/// nobody knows yet whether the touchpad keeps its haptic strength
async fn resume_task(
    conn: Connection,
    bar: Arc<Bar>,
    iface: InterfaceRef<Daemon>,
) -> zbus::Result<()> {
    let login: zbus::Proxy<'_> = zbus::proxy::Builder::new(&conn)
        .destination(LOGIN_NAME)?
        .path(LOGIN_PATH)?
        .interface("org.freedesktop.login1.Manager")?
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await?;
    let mut sleeps = login.receive_signal("PrepareForSleep").await?;
    while let Some(signal) = sleeps.next().await {
        if signal.body().deserialize::<bool>() == Ok(false) {
            bar.redraw();
            tokio::spawn(touchpad_task(iface.clone(), 5));
        }
    }
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> zbus::Result<()> {
    let state: Value = fs::read_to_string(STATE_FILE)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default();
    let config = thermal::load_toml(CONFIG_PATHS);
    let default_map: Map = config
        .get("power_profiles")
        .and_then(|table| table.as_table())
        .into_iter()
        .flatten()
        .filter_map(|(power, thermal)| Some((power.clone(), thermal.as_str()?.to_string())))
        .collect();
    let bar = Bar::new(&state["glow_bar"]);
    let thermal = Thermal::load();
    let touchpad = Touchpad::new(&state["touchpad"]);
    let core = Arc::new(Core {
        default_map,
        settings: Mutex::new(Settings {
            follow: state["follow_power_profile"].as_bool().unwrap_or(false),
            map: serde_json::from_value(state["power_profile_map"].clone()).unwrap_or_default(),
        }),
        announced: Mutex::new(Announced {
            thermal_profile: thermal.current(),
            thermal_profiles: thermal.names(),
            thermal_detail: thermal.detail().to_string(),
            mode: bar.mode(),
            brightness: bar.brightness(),
            config: bar.config().to_string(),
            wants_audio: bar.wants_audio(),
            haptics: touchpad.strength(),
            haptics_available: touchpad.available(),
        }),
        agent: Mutex::new(None),
        audio_from: Mutex::new(None),
        bar: bar.clone(),
        touchpad,
    });
    bar.start();

    let conn = zbus::connection::Builder::system()?
        .name(BUS_NAME)?
        .serve_at(PATH, Daemon { core })?
        .build()
        .await?;
    let iface = conn.object_server().interface::<_, Daemon>(PATH).await?;

    tokio::spawn(thermal_task(iface.clone()));
    tokio::spawn(touchpad_task(iface.clone(), 30));
    let follower = power_profile_task(conn.clone(), iface.clone());
    let resumer = resume_task(conn.clone(), bar, iface);
    let (followed, resumed) = tokio::join!(follower, resumer);
    followed.and(resumed)
}
