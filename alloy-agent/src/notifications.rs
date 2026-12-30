//! watches the session bus for notifications coming and going, without
//! being a notification server: a second connection that turns itself into
//! a bus monitor and only listens.

use std::collections::{BTreeMap, HashMap};

use alloy_common::DaemonProxy;
use futures_util::StreamExt;
use serde_json::json;
use zbus::message::Type;
use zbus::zvariant::OwnedValue;
use zbus::{Message, MessageStream};

// a Notify call says what the notification is, its reply says which id it
// got, and NotificationClosed says when that id is done with
const RULES: &[&str] = &[
    "type='method_call',interface='org.freedesktop.Notifications',member='Notify'",
    "type='method_return',sender='org.freedesktop.Notifications'",
    "type='signal',interface='org.freedesktop.Notifications',member='NotificationClosed'",
];

const CLOSED_EXPIRED: u32 = 1;

type NotifyArgs = (
    String,
    u32,
    String,
    String,
    String,
    Vec<String>,
    HashMap<String, OwnedValue>,
    i32,
);

struct Notification {
    app: String,
    urgency: u32,
    /// its popup timed out without anyone dismissing it
    expired: bool,
}

struct Call {
    app: String,
    urgency: u32,
    replaces: u32,
}

#[derive(Default)]
pub struct Tracker {
    /// Notify calls waiting for their reply, by caller and serial
    calls: HashMap<(String, u32), Call>,
    pending: BTreeMap<u32, Notification>,
}

#[derive(Debug, PartialEq)]
pub enum Event {
    /// a new notification, with the app's name and its urgency
    Arrived(String, u32),
    /// the pending set changed without anything new arriving
    Changed,
}

impl Tracker {
    fn notify(&mut self, caller: String, serial: u32, args: NotifyArgs) {
        let (app, replaces, _, _, _, _, hints, _) = args;
        let urgency = hints
            .get("urgency")
            .and_then(|value| u8::try_from(value).ok())
            .unwrap_or(1);
        // replies normally come straight away. if they stop coming, don't grow forever
        if self.calls.len() > 200 {
            self.calls.clear();
        }
        self.calls.insert(
            (caller, serial),
            Call {
                app,
                urgency: urgency.into(),
                replaces,
            },
        );
    }

    fn reply(&mut self, caller: String, serial: u32, id: u32) -> Option<Event> {
        let call = self.calls.remove(&(caller, serial))?;
        // an app updating its own notification (a progress bar, say) isn't news
        let update = call.replaces != 0 && self.pending.contains_key(&id);
        let notification = Notification {
            app: call.app.clone(),
            urgency: call.urgency,
            expired: false,
        };
        self.pending.insert(id, notification);
        // the desktop doesn't always say when an old one leaves its history
        while self.pending.len() > 200 {
            self.pending.pop_first();
        }
        Some(if update {
            Event::Changed
        } else {
            Event::Arrived(call.app, call.urgency)
        })
    }

    fn closed(&mut self, id: u32, reason: u32) -> Option<Event> {
        if reason == CLOSED_EXPIRED {
            let notification = self.pending.get_mut(&id)?;
            notification.expired = true;
        } else {
            self.pending.remove(&id)?;
        }
        Some(Event::Changed)
    }

    pub fn handle(&mut self, message: &Message) -> Option<Event> {
        let header = message.header();
        let body = message.body();
        match header.message_type() {
            Type::MethodCall if header.member()?.as_str() == "Notify" => {
                let caller = header.sender()?.to_string();
                self.notify(
                    caller,
                    header.primary().serial_num().get(),
                    body.deserialize().ok()?,
                );
                None
            }
            Type::MethodReturn => {
                let caller = header.destination()?.to_string();
                let serial = header.reply_serial()?.get();
                // checked before reading the body: most replies aren't for a Notify
                if !self.calls.contains_key(&(caller.clone(), serial)) {
                    return None;
                }
                self.reply(caller, serial, body.deserialize().ok()?)
            }
            Type::Signal if header.member()?.as_str() == "NotificationClosed" => {
                let (id, reason) = body.deserialize().ok()?;
                self.closed(id, reason)
            }
            _ => None,
        }
    }

    pub fn pending_json(&self) -> String {
        let list: Vec<_> = self
            .pending
            .iter()
            .map(|(id, n)| json!({"id": id, "app": n.app, "urgency": n.urgency, "expired": n.expired}))
            .collect();
        json!(list).to_string()
    }
}

async fn monitor() -> zbus::Result<MessageStream> {
    let session = zbus::Connection::session().await?;
    session
        .call_method(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            Some("org.freedesktop.DBus.Monitoring"),
            "BecomeMonitor",
            &(RULES, 0u32),
        )
        .await?;
    Ok(MessageStream::from(session))
}

pub async fn run(daemon: &DaemonProxy<'_>) -> zbus::Result<()> {
    let mut messages = monitor().await?;
    let mut daemon_owners = daemon.inner().receive_owner_changed().await?;
    let mut tracker = Tracker::default();
    // so the daemon drops whatever an earlier agent told it
    report(daemon.agent_pending(&tracker.pending_json()).await);
    loop {
        tokio::select! {
            message = messages.next() => {
                // the stream ends when the session bus goes, and so do we
                let Some(message) = message else { return Ok(()) };
                match tracker.handle(&message?) {
                    Some(Event::Arrived(app, urgency)) => {
                        report(daemon.agent_notification(&app, urgency).await);
                        report(daemon.agent_pending(&tracker.pending_json()).await);
                    }
                    Some(Event::Changed) => report(daemon.agent_pending(&tracker.pending_json()).await),
                    None => {}
                }
            }
            Some(owner) = daemon_owners.next() => {
                // alloyd restarted and has forgotten what's waiting
                if owner.is_some() {
                    report(daemon.agent_pending(&tracker.pending_json()).await);
                }
            }
        }
    }
}

fn report(result: zbus::Result<()>) {
    if let Err(e) = result {
        eprintln!(
            "alloy-agent: alloyd didn't take that: {}",
            alloy_common::plain_error(&e)
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(app: &str, replaces: u32, urgency: Option<u8>) -> NotifyArgs {
        let hints = urgency
            .map(|u| ("urgency".to_string(), OwnedValue::from(u)))
            .into_iter()
            .collect();
        (
            app.to_string(),
            replaces,
            String::new(),
            "hi".to_string(),
            String::new(),
            vec![],
            hints,
            -1,
        )
    }

    // key order depends on which serde_json features the rest of the build
    // turned on, so compare what the text means
    fn parsed(text: &str) -> serde_json::Value {
        serde_json::from_str(text).unwrap()
    }

    #[test]
    fn a_notification_arrives_expires_and_is_dismissed() {
        let mut tracker = Tracker::default();
        tracker.notify(":1.5".to_string(), 10, args("Mail", 0, Some(2)));
        assert_eq!(tracker.pending_json(), "[]");
        // someone else's reply with the same serial isn't ours
        assert_eq!(tracker.reply(":1.9".to_string(), 10, 3), None);
        assert_eq!(
            tracker.reply(":1.5".to_string(), 10, 7),
            Some(Event::Arrived("Mail".to_string(), 2))
        );
        assert_eq!(
            parsed(&tracker.pending_json()),
            parsed(r#"[{"app":"Mail","expired":false,"id":7,"urgency":2}]"#)
        );

        assert_eq!(tracker.closed(7, CLOSED_EXPIRED), Some(Event::Changed));
        assert_eq!(
            parsed(&tracker.pending_json()),
            parsed(r#"[{"app":"Mail","expired":true,"id":7,"urgency":2}]"#)
        );
        assert_eq!(tracker.closed(7, 2), Some(Event::Changed));
        assert_eq!(tracker.pending_json(), "[]");
        assert_eq!(tracker.closed(7, 2), None);
    }

    #[test]
    fn an_update_is_not_a_new_arrival() {
        let mut tracker = Tracker::default();
        tracker.notify(":1.5".to_string(), 1, args("Copy", 0, None));
        assert_eq!(
            tracker.reply(":1.5".to_string(), 1, 4),
            Some(Event::Arrived("Copy".to_string(), 1))
        );
        tracker.notify(":1.5".to_string(), 2, args("Copy", 4, None));
        assert_eq!(
            tracker.reply(":1.5".to_string(), 2, 4),
            Some(Event::Changed)
        );
        // replacing something that's already gone is new again
        tracker.closed(4, 3);
        tracker.notify(":1.5".to_string(), 3, args("Copy", 4, None));
        assert_eq!(
            tracker.reply(":1.5".to_string(), 3, 4),
            Some(Event::Arrived("Copy".to_string(), 1))
        );
    }
}
