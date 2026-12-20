//! External integrations: encrypted WebDAV/LLM settings and MCP HTTP gateway.

pub mod mcp;
pub mod settings;

pub use mcp::*;
pub use settings::*;
pub(crate) mod webdav;
