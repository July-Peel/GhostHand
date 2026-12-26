//! External integrations: encrypted WebDAV/LLM settings and MCP HTTP gateway.

pub mod mcp;
pub(crate) mod mcp_approval;
pub mod settings;

pub use mcp::*;
pub use settings::*;
pub(crate) mod webdav;
