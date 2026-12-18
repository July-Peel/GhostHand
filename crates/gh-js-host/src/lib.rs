//! Replaceable restricted JS host abstraction (Stage 1 A05 / Stage 4 M01).
//!
//! Keeps QuickJS or alternate runtime engines behind a clean trait boundary so engine swaps
//! or interruption-safety fallbacks never leak into `gh-music`, `server`, or `agent/core`.

pub mod limits;
pub mod lx;
pub mod network;
pub mod polyfill;
pub mod runtime;

pub use limits::*;
pub use lx::*;
pub use network::*;
pub use polyfill::*;
pub use runtime::*;
