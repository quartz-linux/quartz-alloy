//! the bus side: one connection, alloyd's proxy, and its properties read in one go.

use std::collections::HashMap;
use std::fmt;

use alloy_common::{BUS_NAME, DaemonProxy, INTERFACE, PATH};
use futures_lite::{Stream, StreamExt, stream};
use zbus::fdo::{DBusProxy, PropertiesProxy};
use zbus::zvariant::OwnedValue;

use crate::model::{Glow, Props, Status};

#[derive(Clone, Debug, PartialEq)]
pub enum Failure {
    NotRunning,
    /// the daemon is there but doesn't have this method or property yet
    TooOld,
    Other(String),
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Failure::NotRunning => write!(f, "alloyd isn't running"),
            Failure::TooOld => write!(f, "This needs a newer alloyd"),
            Failure::Other(message) => write!(f, "{message}"),
        }
    }
}

impl From<zbus::Error> for Failure {
    fn from(error: zbus::Error) -> Failure {
        let name = match &error {
            zbus::Error::MethodError(name, _, _) => name.to_string(),
            zbus::Error::FDO(fdo) => format!("{fdo:?}"),
            _ => String::new(),
        };
        let short = name
            .rsplit('.')
            .next()
            .unwrap_or("")
            .split('(')
            .next()
            .unwrap_or("");
        match short {
            "ServiceUnknown" | "NameHasNoOwner" => Failure::NotRunning,
            "UnknownMethod" | "UnknownProperty" | "UnknownInterface" => Failure::TooOld,
            _ => match error {
                zbus::Error::FDO(fdo) => Failure::Other(fdo.to_string()),
                other => Failure::Other(alloy_common::plain_error(&other)),
            },
        }
    }
}

impl From<zbus::fdo::Error> for Failure {
    fn from(error: zbus::fdo::Error) -> Failure {
        zbus::Error::from(error).into()
    }
}

/// ALLOY_BUS=session points the app at a daemon on the session bus, which is where the mock
/// in examples/ lives
pub fn on_session_bus() -> bool {
    std::env::var("ALLOY_BUS").is_ok_and(|bus| bus == "session")
}

#[derive(Clone)]
pub struct Daemon {
    pub proxy: DaemonProxy<'static>,
    properties: PropertiesProxy<'static>,
    bus: DBusProxy<'static>,
}

impl Daemon {
    /// this only needs the bus itself. it works with no alloyd on it
    pub async fn connect() -> zbus::Result<Daemon> {
        let connection = if on_session_bus() {
            zbus::Connection::session().await?
        } else {
            zbus::Connection::system().await?
        };
        Ok(Daemon {
            proxy: DaemonProxy::builder(&connection)
                .cache_properties(zbus::proxy::CacheProperties::No)
                .build()
                .await?,
            properties: PropertiesProxy::builder(&connection)
                .destination(BUS_NAME)?
                .path(PATH)?
                .build()
                .await?,
            bus: DBusProxy::new(&connection).await?,
        })
    }

    pub async fn props(&self) -> Result<Props, Failure> {
        let interface = INTERFACE.try_into().map_err(zbus::Error::from)?;
        let mut all = self.properties.get_all(interface).await?;
        Ok(props_from(&mut all))
    }

    pub async fn status(&self) -> Result<Status, Failure> {
        let json = self.proxy.get_status().await?;
        serde_json::from_str(&json).map_err(|error| {
            Failure::Other(format!("alloyd sent a status this app can't read: {error}"))
        })
    }

    /// yields whenever a property changed or alloyd came or went
    pub async fn changes(&self) -> zbus::Result<impl Stream<Item = ()> + use<>> {
        let properties = self.properties.receive_properties_changed().await?;
        let owner = self
            .bus
            .receive_name_owner_changed_with_args(&[(0, BUS_NAME)])
            .await?;
        Ok(stream::or(properties.map(|_| ()), owner.map(|_| ())))
    }
}

fn take<T: TryFrom<OwnedValue>>(all: &mut HashMap<String, OwnedValue>, name: &str) -> Option<T> {
    all.remove(name)?.try_into().ok()
}

fn take_json<T: serde::de::DeserializeOwned>(
    all: &mut HashMap<String, OwnedValue>,
    name: &str,
) -> Option<T> {
    serde_json::from_str(&take::<String>(all, name)?).ok()
}

fn props_from(all: &mut HashMap<String, OwnedValue>) -> Props {
    let glow = (|| {
        Some(Glow {
            modes: take_json(all, "GlowBarModes")?,
            config: take_json(all, "GlowBarConfig")?,
            mode: take(all, "GlowBarMode")?,
            segments: take::<u32>(all, "GlowBarSegments")? as usize,
        })
    })();
    // the python daemon only had one json blob for the bar
    let old_bar: Option<serde_json::Value> = take_json(all, "GlowBar");
    let old_brightness = old_bar
        .as_ref()
        .and_then(|bar| bar.get("brightness")?.as_u64())
        .map(|brightness| brightness as u32);
    let has_haptics = take(all, "TouchpadHapticsAvailable").unwrap_or(false);
    let map: Option<serde_json::Map<String, serde_json::Value>> = take_json(all, "PowerProfileMap");
    Props {
        thermal_profile: take(all, "ThermalProfile").unwrap_or_default(),
        thermal_profiles: take(all, "ThermalProfiles").unwrap_or_default(),
        follow_power_profile: take(all, "FollowPowerProfile").unwrap_or_default(),
        version: take(all, "Version"),
        brightness: take(all, "GlowBarBrightness").or(old_brightness),
        haptics: take(all, "TouchpadHaptics").filter(|_| has_haptics),
        glow,
        power_profile_map: map.map(|map| {
            map.into_iter()
                .filter_map(|(power, thermal)| Some((power, thermal.as_str()?.to_string())))
                .collect()
        }),
        profiles: take_json(all, "ThermalProfilesDetail"),
        limits: take_json(all, "ThermalLimits").unwrap_or_default(),
    }
}

/// runs one daemon method and hands the entity the error text, or None when it worked
pub fn call<T: 'static, Fut>(
    daemon: Option<&Daemon>,
    cx: &mut gpui_kit::Context<T>,
    method: impl FnOnce(DaemonProxy<'static>) -> Fut + 'static,
    done: impl FnOnce(&mut T, Option<String>, &mut gpui_kit::Context<T>) + 'static,
) where
    Fut: Future<Output = zbus::Result<()>> + 'static,
{
    let proxy = daemon.map(|daemon| daemon.proxy.clone());
    cx.spawn(async move |this, cx| {
        let error = match proxy {
            Some(proxy) => method(proxy).await.err().map(Failure::from),
            None => Some(Failure::NotRunning),
        };
        this.update(cx, |this, cx| {
            done(this, error.map(|error| error.to_string()), cx)
        })
        .ok();
    })
    .detach();
}
