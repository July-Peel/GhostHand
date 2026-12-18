//! 控制器 AI 大脑模块（OpenAI Responses 客户端、持久化会话上下文、ReAct 工具调用与人工确认门控）。

pub mod models;
pub mod provider;
pub mod runner;

pub use models::*;
pub use provider::*;
pub use runner::*;
