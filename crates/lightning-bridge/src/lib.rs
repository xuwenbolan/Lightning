//! The LAN bridge: an HTTP(S) server on the local network through which paired phones reach
//! this desktop, by the built-in web page, by iOS Shortcuts or by a script.
//!
//! - `server`: starting and stopping, the routes
//! - `listener`: the accept loop and its limits
//! - `http`: Host / Origin checks and response headers for every request
//! - `auth`: who is asking (bearer token, signed request, download link)
//! - `signed`: the signed channel for clients that cannot rely on TLS
//! - `pair`: claiming a pairing code
//! - `setup`: one-time downloads for setting up an iPhone (profile, Shortcuts)
//! - `clipboard`, `upload`, `resumable`, `outbox`: the API
//! - `delegate`: what the bridge asks the application
//! - `tls`, `mdns`, `web_ui`: the certificate, the LAN announcement, the page

mod auth;
mod clipboard;
pub mod delegate;
mod http;
mod listener;
pub mod mdns;
mod mobileconfig;
mod outbox;
mod pair;
mod resumable;
pub mod server;
mod setup;
pub mod signed;
pub mod tls;
mod upload;
mod web_ui;

#[cfg(test)]
mod tests;

pub use clipboard::{MAX_CLIPBOARD_BODY_BYTES, MAX_CLIPBOARD_TEXT_BYTES};
pub use delegate::*;
pub use mdns::*;
pub use mobileconfig::{mobileconfig, short_fingerprint, MobileConfig};
pub use server::*;
pub use signed::E2EE_CONTENT_TYPE;
pub use tls::*;
pub use web_ui::ICON_180 as APP_ICON_180_PNG;
