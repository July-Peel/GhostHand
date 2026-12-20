//! Shared TTS configuration defaults, validation, voice catalog, SSML/GEC client, and sentence chunking.

pub mod chunks;
pub mod client;
pub mod config;
pub mod voices;

pub use chunks::*;
pub use client::*;
pub use config::*;
pub use voices::*;
mod gec;
pub mod speech;
mod speech_transport;
