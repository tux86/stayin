//! What every provider has in common: a session that expires, the contract a
//! provider fulfils to keep it alive, and the settings and scheduling around
//! it. Nothing in here knows about any particular provider.

pub mod keeper;
pub mod provider;
pub mod session;
pub mod settings;
pub mod timefmt;
