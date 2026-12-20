//! Replaceable restricted JS host abstraction (Stage 1 A05 / Stage 4 M01).
//!
//! Keeps QuickJS or alternate runtime engines behind a clean trait boundary so engine swaps
//! or interruption-safety fallbacks never leak into `gh-music`, `server`, or `agent/core`.

pub mod evaluator;
pub mod evaluator_models;
pub mod limits;
pub mod lx;
pub mod network;
pub mod polyfill;
pub mod rsa_crypto;
pub mod rsa_crypto_models;
pub mod runtime;
pub mod vm;
pub mod vm_models;

pub use evaluator::*;
pub use evaluator_models::*;
pub use limits::*;
pub use lx::*;
pub use network::*;
pub use polyfill::*;
pub use rsa_crypto::*;
pub use runtime::*;
pub use vm::*;
pub use vm_models::*;
