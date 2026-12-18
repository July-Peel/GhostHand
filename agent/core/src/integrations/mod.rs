//! External Core integrations: signed binary updates, terminal sessions, SSH guard, and browser status.

pub mod browser;
pub mod ssh;
pub mod terminal;
pub mod update;

pub use browser::*;
pub use ssh::*;
pub use terminal::*;
pub use update::*;
