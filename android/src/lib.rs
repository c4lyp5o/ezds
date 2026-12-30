//! ezds on Android: the emulator with touch controls, gamepads and the
//! system file picker. The geometry and drawing are plain code, tested on
//! the desktop; the event loop and Java calls build only for Android.

pub mod app;
mod layout;
mod overlay;
#[cfg(target_os = "android")]
mod platform;
mod store;
