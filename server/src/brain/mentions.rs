//! Resolve explicit device references for the current model input only.
use crate::AppState;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

fn boundary(ch: char) -> bool {
    ch.is_whitespace()
        || ch.is_ascii_punctuation() && !matches!(ch, '@' | '-' | '_')
        || matches!(
            ch,
            '，' | '。'
                | '、'
                | '；'
                | '：'
                | '？'
                | '！'
                | '（'
                | '）'
                | '“'
                | '”'
                | '【'
                | '】'
                | '《'
                | '》'
                | '…'
        )
}

pub(super) async fn resolve(state: &AppState, current: &str, prompt: &str) -> Vec<Value> {
    if !prompt.contains('@') {
        return vec![];
    }
    let Ok(list) = crate::integrations::mcp::devices(state).await else {
        return vec![];
    };
    let mut names = HashMap::new();
    for row in &list {
        if let Some(name) = row["name"].as_str().filter(|s| !s.is_empty()) {
            names
                .entry(name)
                .and_modify(|v| *v = None)
                .or_insert(Some(row));
        }
    }
    for row in &list {
        if let Some(id) = row["id"].as_str() {
            names.insert(id, Some(row));
        }
    }
    let mut names: Vec<_> = names.into_iter().collect();
    names.sort_by_key(|(name, _)| std::cmp::Reverse(name.len()));
    let mut seen = HashSet::new();
    let mut refs = vec![];
    let mut end = 0;
    for (i, _) in prompt.match_indices('@') {
        if i < end
            || prompt[..i]
                .chars()
                .next_back()
                .is_some_and(|c| !boundary(c) && !matches!(c, '\u{3400}'..='\u{9fff}'))
        {
            continue;
        }
        let tail = &prompt[i + 1..];
        for &(name, row) in &names {
            let Some(after) = tail.strip_prefix(name) else {
                continue;
            };
            if after.chars().next().is_some_and(|c| !boundary(c)) {
                continue;
            }
            end = i + 1 + name.len();
            if let Some(d) = row {
                let id = d["id"].as_str().unwrap_or_default();
                if id != current && seen.insert(id) {
                    refs.push(json!({"device_id":id,"name":d["name"],"platform":d["platform"],"arch":d["arch"],
                        "conn_state":d["conn_state"],"os_version":d["os_version"],"desktop_state":d["desktop_state"],
                        "battery_pct":d["battery_pct"],"charging":d["charging"],"last_seen_at":d["last_seen_at"],
                        "source":d["source"],"mcp_ready":d["mcp_ready"],"task_state":d["task_state"]}));
                }
            } else {
                refs.push(json!({"name":name,"error":"同名设备，请先询问设备 ID。"}));
            }
            break;
        }
        if refs.len() >= 32 {
            break;
        }
    }
    refs
}
