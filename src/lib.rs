//! stayin keeps credentials alive.
//!
//! - [`core`] — what every provider has in common: sessions, the provider
//!   contract, settings and the keep-alive pass.
//! - [`providers`] — one module per source of sessions (AWS first).
//! - [`cli`] — the commands that run without drawing anything.
//! - [`tui`] — the dashboard.
//! - [`net`] — the HTTPS client every network call is made with.
//! - [`os`] — clipboard, browser and notifications.
//! - [`app`] — the providers and settings every entry point starts from.
//! - [`service`] — `stayin service`: `watch` under systemd or launchd.
//! - [`update`] — `stayin update`, the only code that contacts GitHub.
//!
//! Dependencies point one way: `core` knows no provider, and a provider never
//! depends on the command line or the dashboard, so each part can be tested,
//! and later split out, on its own.

pub mod app;
pub mod cli;
pub mod core;
pub mod net;
pub mod os;
pub mod providers;
pub mod service;
pub mod tui;
pub mod update;
