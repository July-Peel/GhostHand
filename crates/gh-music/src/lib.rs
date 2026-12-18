//! Shared music domain library (player-independent).
//!
//! Used by both server source validation and Windows/Android Core resolution & download verification.

pub mod integrity;
pub mod matching;
pub mod quality;
pub mod track;

pub use integrity::*;
pub use matching::*;
pub use quality::*;
pub use track::*;
