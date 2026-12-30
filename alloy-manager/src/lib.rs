//! alloy: the control panel for the googlebook. it shows temperatures, fans and battery,
//! and changes thermal profiles and the glow bar through alloyd on the system bus, so it
//! never needs root itself.

mod about;
pub mod app;
pub mod assets;
mod daemon;
mod glowbar;
mod model;
mod overview;
mod profiles;
mod sensors;
mod temperatures;
mod ui;
