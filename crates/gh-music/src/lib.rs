//! Shared music domain library (player-independent).
//!
//! Used by both server source validation and Windows/Android Core resolution & download verification.

pub mod catalog;
pub mod health;
pub mod integrity;
pub mod intent;
pub mod lyrics;
pub mod matching;
pub mod quality;
pub mod registry;
pub mod resolver;
pub mod track;

pub use catalog::*;
pub use health::*;
pub use integrity::*;
pub use intent::*;
pub use lyrics::*;
pub use matching::*;
pub use quality::*;
pub use registry::*;
pub use resolver::*;
pub use track::*;
