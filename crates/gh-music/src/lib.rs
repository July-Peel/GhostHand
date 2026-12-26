//! Shared music domain library (player-independent).
//!
//! Used by both server source validation and Windows/Android Core resolution & download verification.

pub mod catalog;
pub mod engine;
pub mod engine_models;
pub mod health;
pub mod integrity;
pub mod intent;
pub mod lyrics;
pub mod matching;
pub mod quality;
pub mod registry;
pub mod resolver;
mod selection;
pub use selection::{AudioChoice, AudioSelection, ExcludedChoice};
pub mod selector;
pub mod selector_models;
pub mod stream_models;
pub mod track;
mod verification;

pub use catalog::*;
pub use engine::*;
pub use engine_models::*;
pub use health::*;
pub use integrity::*;
pub use intent::*;
pub use lyrics::*;
pub use matching::*;
pub use quality::*;
pub use registry::*;
pub use resolver::*;
pub use selector::*;
pub use selector_models::*;
pub use stream_models::*;
pub use track::*;
pub mod media;
