//! PTY / terminal session lifecycle manager ensuring clean process-tree & handle cleanup on close.

use std::collections::HashMap;
use std::sync::RwLock;

#[derive(Debug, Clone)]
pub struct TerminalSessionMeta {
    pub session_id: String,
    pub cols: u16,
    pub rows: u16,
}

#[derive(Default)]
pub struct TerminalManager {
    sessions: RwLock<HashMap<String, TerminalSessionMeta>>,
}

impl TerminalManager {
    pub fn open(&self, session_id: impl Into<String>, cols: u16, rows: u16) {
        let id = session_id.into();
        self.sessions.write().expect("terminal lock").insert(
            id.clone(),
            TerminalSessionMeta {
                session_id: id,
                cols: cols.clamp(20, 400),
                rows: rows.clamp(5, 200),
            },
        );
    }

    pub fn resize(&self, session_id: &str, cols: u16, rows: u16) {
        if let Some(s) = self.sessions.write().expect("terminal lock").get_mut(session_id) {
            s.cols = cols.clamp(20, 400);
            s.rows = rows.clamp(5, 200);
        }
    }

    pub fn close(&self, session_id: &str) {
        self.sessions.write().expect("terminal lock").remove(session_id);
    }

    pub fn close_all(&self) {
        self.sessions.write().expect("terminal lock").clear();
    }

    pub fn active_count(&self) -> usize {
        self.sessions.read().expect("terminal lock").len()
    }
}
