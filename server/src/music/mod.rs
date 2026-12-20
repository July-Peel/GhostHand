//! Music sources management, device push/sync, TTS config, and 2.0 Web music request orchestration.

mod contract;
pub mod requests;
pub mod sources;
pub(crate) mod speech;
pub(crate) mod sync;
pub mod tts;

pub use requests::*;
pub use sources::*;
pub use tts::*;
pub(crate) mod verify;
