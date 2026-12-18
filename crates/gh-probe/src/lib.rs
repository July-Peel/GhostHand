//! GhostHand 2.0 shared probe domain library.
//!
//! Holds no WebSocket connections, user credentials, or device tokens.
//! Provides the single canonical implementation of:
//! - TCPing target normalization and change-retirement detection (`target`)
//! - Device probe eligibility evaluation (`eligibility`)
//! - Network quality statistics and rollup buckets (`network_stats`, Stage 1 §4.4)
//! - Host resource monotonic counter delta calculation (`delta`, Stage 1 §4.5)

pub mod delta;
pub mod eligibility;
pub mod network_stats;
pub mod target;

pub use delta::*;
pub use eligibility::*;
pub use network_stats::*;
pub use target::*;
