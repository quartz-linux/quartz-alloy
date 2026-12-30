//! alloy-agent: tells alloyd what only the desktop session can see.
//!
//! alloyd runs as root on the system bus. it can't see the session's
//! notifications or hear what's playing, so this runs as the logged-in user
//! and passes both on for the glow bar.

mod audio;
mod notifications;

use std::process::exit;

use alloy_common::DaemonProxy;

async fn run() -> zbus::Result<()> {
    let system = zbus::Connection::system().await?;
    // everything here asks or listens directly, a property cache would only add wakeups
    let daemon = DaemonProxy::builder(&system)
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await?;
    let (notifications, audio) = tokio::join!(notifications::run(&daemon), audio::run(&daemon));
    notifications.and(audio)
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    if let Err(e) = run().await {
        eprintln!("alloy-agent: {e}");
        exit(1);
    }
}
