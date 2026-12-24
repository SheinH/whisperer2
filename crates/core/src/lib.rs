//! What happens between a hotkey and text in the focused app.
//!
//! - [`engine`] is the state machine: events in, effects out, no I/O.
//! - [`inserter`] puts transcripts into other apps, without ever inserting one twice.
//! - [`controller`] connects the two with the microphone, the network and the native shell.
//! - [`config`] and [`service`] are the settings.

pub mod config;
pub mod controller;
pub mod engine;
pub mod inserter;
mod latency;
pub mod service;

pub use config::Config;
pub use controller::Controller;
