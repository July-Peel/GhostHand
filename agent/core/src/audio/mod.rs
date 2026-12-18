//! Core Audio Engine: source sync, TTS, loopback Range proxy, playback coordinator,
//! SQLite `audio-jobs.db` persistent downloads, and dual search cache (Stage 4 M01–M08).

pub mod downloads;
pub mod local_proxy;
pub mod player;
pub mod runtime;
pub mod storage;
pub mod sync;
pub mod tts;

pub use downloads::*;
pub use local_proxy::*;
pub use player::*;
pub use runtime::*;
pub use storage::*;
pub use sync::*;
pub use tts::*;
