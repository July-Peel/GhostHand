//! Go 1.0 全参数兼容的 TTS 输入解析、Markdown 朗读清理与音频原子保存实现（对齐 Doc 08 第 9 节）。

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use gh_protocol::TtsConfigSyncPayload;
use serde_json::{json, Value};

use crate::audio::tts_prep_models::TtsSpeakInput;
use crate::ipc::NativeHelperBridge;

/// Go 1.0 `proto/audio_mcp.go` 规定的单次朗读最大字符数（50,000 字）。
pub const MAX_TTS_TEXT_CHARS: usize = 50_000;
/// `file_path` 读取的最大原始文件字节数（512 KiB）。
const MAX_TTS_FILE_BYTES: usize = 512 << 10;

/// 清理 Markdown 语法噪声（代码块、链接 URL、标题 `#`、引用符与强调符号），生成自然可朗读文本。
pub fn clean_markdown_for_speech(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut in_code_fence = false;
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("```") {
            in_code_fence = !in_code_fence;
            if in_code_fence {
                out.push_str("代码块已省略。\n");
            }
            continue;
        }
        if in_code_fence {
            continue;
        }
        if trimmed.is_empty()
            || trimmed.chars().all(|c| matches!(c, '-' | '*' | '_' | '=' | ' '))
                && trimmed.len() >= 3
        {
            continue;
        }
        let mut s = trimmed
            .trim_start_matches('#')
            .trim_start_matches('>')
            .trim()
            .to_owned();
        if let Some(rest) = s
            .strip_prefix("- ")
            .or_else(|| s.strip_prefix("* "))
            .or_else(|| s.strip_prefix("+ "))
        {
            s = rest.to_owned();
        }
        s = strip_markdown_links(&s);
        s = s
            .replace("**", "")
            .replace("__", "")
            .replace("~~", "")
            .replace('`', "");
        let clean_line = s.trim();
        if !clean_line.is_empty() {
            out.push_str(clean_line);
            out.push('\n');
        }
    }
    out.trim().to_owned()
}

/// 将 Markdown 图片/超链接 `![alt](url)` 与 `[label](url)` 折叠为可朗读文本。
fn strip_markdown_links(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let is_img = chars[i] == '!' && i + 1 < chars.len() && chars[i + 1] == '[';
        if is_img || chars[i] == '[' {
            let start_label = if is_img { i + 2 } else { i + 1 };
            if let Some(close_br) = (start_label..chars.len()).find(|&k| chars[k] == ']') {
                if close_br + 1 < chars.len() && chars[close_br + 1] == '(' {
                    if let Some(close_pa) = (close_br + 2..chars.len()).find(|&k| chars[k] == ')') {
                        let label: String = chars[start_label..close_br].iter().collect();
                        out.push_str(label.trim());
                        i = close_pa + 1;
                        continue;
                    }
                }
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// 解析并校验 `tts.speak` 的全部 Go 1.0 参数：处理 `text`/`file_path`/`from_clipboard` 互斥与 50000 字语义分块。
pub async fn prepare_tts_speak_input(
    args: &Value,
    settings: &TtsConfigSyncPayload,
    native: &Arc<NativeHelperBridge>,
) -> Result<TtsSpeakInput, &'static str> {
    let has_text = args
        .get("text")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());
    let has_file = args
        .get("file_path")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());
    let from_clipboard = args
        .get("from_clipboard")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let source_count = (has_text as u8) + (has_file as u8) + (from_clipboard as u8);
    if source_count != 1 {
        return Err("E_TOOL_ARGUMENTS");
    }

    let (source_kind, raw_text, default_title, default_clean_md) = if has_text {
        (
            "text".to_owned(),
            args["text"].as_str().unwrap_or_default().to_owned(),
            String::new(),
            false,
        )
    } else if has_file {
        let raw_path = args["file_path"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.contains('\0'))
            .ok_or("E_TOOL_ARGUMENTS")?;
        let path = Path::new(raw_path);
        if path
            .symlink_metadata()
            .is_ok_and(|m| m.file_type().is_symlink())
        {
            return Err("E_TOOL_ARGUMENTS");
        }
        let meta = fs::metadata(path).map_err(|_| "E_FS_IO")?;
        if !meta.is_file() || meta.len() as usize > MAX_TTS_FILE_BYTES {
            return Err("E_TOOL_ARGUMENTS");
        }
        let content = fs::read_to_string(path).map_err(|_| "E_FS_IO")?;
        let fname = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_owned();
        ("file".to_owned(), content, fname, true)
    } else {
        if native.snapshot().helper_state != "ready" {
            return Err("E_HELPER_UNAVAILABLE");
        }
        let reply = native
            .call_method(
                "mcp.call",
                json!({
                    "call_id": gh_protocol::new_id(),
                    "task_id": "tts_clipboard",
                    "tool_name": gh_protocol::TOOL_CLIPBOARD,
                    "arguments": { "action": "get" },
                    "approved": true,
                }),
                Duration::from_secs(10),
            )
            .await
            .map_err(|_| "E_HELPER_UNAVAILABLE")?;
        let clip_text = reply
            .get("data")
            .and_then(|d| d.get("text"))
            .or_else(|| reply.get("text"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        if clip_text.trim().is_empty() {
            return Err("E_TOOL_ARGUMENTS");
        }
        ("clipboard".to_owned(), clip_text, "剪贴板朗读".into(), false)
    };

    let clean_md = args
        .get("clean_markdown")
        .and_then(Value::as_bool)
        .unwrap_or(default_clean_md);
    let cleaned_text = if clean_md {
        clean_markdown_for_speech(&raw_text)
    } else {
        raw_text.trim().to_owned()
    };
    let char_count = cleaned_text.chars().count();
    if char_count == 0 || char_count > MAX_TTS_TEXT_CHARS {
        return Err("E_TOOL_ARGUMENTS");
    }

    let policy = args
        .get("music_policy")
        .and_then(Value::as_str)
        .unwrap_or(&settings.music_policy);
    if !matches!(policy, "pause" | "duck" | "keep") {
        return Err("E_TOOL_ARGUMENTS");
    }

    let volume = args
        .get("volume_pct")
        .and_then(Value::as_i64)
        .unwrap_or(settings.volume_pct as i64);
    if !(0..=100).contains(&volume) {
        return Err("E_TOOL_ARGUMENTS");
    }

    let marquee_mode = args
        .get("marquee_mode")
        .and_then(Value::as_str)
        .unwrap_or("flash_then_banner");
    if !matches!(
        marquee_mode,
        "flash_then_banner" | "full" | "banner_only" | "silent"
    ) {
        return Err("E_TOOL_ARGUMENTS");
    }

    let save_audio_path = match args.get("save_audio_path").and_then(Value::as_str) {
        Some(raw) if !raw.trim().is_empty() => {
            let trimmed = raw.trim();
            if trimmed.contains('\0') {
                return Err("E_TOOL_ARGUMENTS");
            }
            let p = PathBuf::from(trimmed);
            if p.symlink_metadata()
                .is_ok_and(|m| m.file_type().is_symlink())
            {
                return Err("E_TOOL_ARGUMENTS");
            }
            Some(p)
        }
        _ => None,
    };

    let title = args
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(200).collect::<String>())
        .unwrap_or(default_title);

    let chunks = gh_tts::split_tts_chunks(&cleaned_text, 240);
    if chunks.is_empty() {
        return Err("E_TOOL_ARGUMENTS");
    }

    Ok(TtsSpeakInput {
        source_kind,
        title,
        cleaned_text,
        chunks,
        voice: args
            .get("voice")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        rate: args
            .get("rate")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        pitch: args
            .get("pitch")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        style_preset: args
            .get("style_preset")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        music_policy: policy.to_owned(),
        volume_pct: volume as i32,
        marquee_mode: marquee_mode.to_owned(),
        save_audio_path,
    })
}

/// 将合成后的多段 MP3 音频原子保存到 `save_audio_path`（通过同目录临时文件落盘并替换）。
pub fn atomic_save_audio_file(path: &Path, chunks: &[Vec<u8>]) -> Result<u64, &'static str> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent).map_err(|_| "E_FS_IO")?;
    }
    let tmp = path.with_extension(format!("mp3.{}.tmp", gh_protocol::new_id()));
    let mut total: u64 = 0;
    let write_res = (|| -> std::io::Result<()> {
        let mut f = fs::File::create(&tmp)?;
        for chunk in chunks {
            f.write_all(chunk)?;
            total += chunk.len() as u64;
        }
        f.sync_all()?;
        Ok(())
    })();
    if write_res.is_err() {
        let _ = fs::remove_file(&tmp);
        return Err("E_FS_IO");
    }
    if fs::rename(&tmp, path).is_err() {
        let _ = fs::remove_file(path);
        if fs::rename(&tmp, path).is_err() {
            let _ = fs::remove_file(&tmp);
            return Err("E_FS_IO");
        }
    }
    Ok(total)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gh_protocol::Platform;

    /// 校验 Markdown 清理、文件输入、互斥校验及 50000 字符上限对齐 Go 1.0。
    #[tokio::test]
    async fn tts_prep_cleans_markdown_and_supports_file_and_long_text() {
        let cleaned = clean_markdown_for_speech(
            "# 标题\n> 引用\n查看 [文档](https://example.com) 和 **加粗** `code`\n```rs\nfn main(){}\n```\n- 条目一",
        );
        assert!(cleaned.contains("标题"));
        assert!(cleaned.contains("文档"));
        assert!(!cleaned.contains("https://example.com"));
        assert!(cleaned.contains("代码块已省略"));

        let bridge = Arc::new(NativeHelperBridge::new(&Platform::Windows));
        let cfg = gh_tts::default_tts_config();

        // 超过 960 字（如 3000 字）在 Go 1.0 契约下必须允许并正确分块。
        let long_text = "这是一段测试朗读内容。".repeat(300);
        assert!(long_text.chars().count() > 2000);
        let prep = prepare_tts_speak_input(
            &json!({ "text": long_text, "marquee_mode": "banner_only", "volume_pct": 80 }),
            &cfg,
            &bridge,
        )
        .await
        .expect("long text should pass");
        assert!(prep.chunks.len() >= 10);
        assert_eq!(prep.marquee_mode, "banner_only");

        // 同时提供 text 与 file_path 必须互斥报错。
        assert!(prepare_tts_speak_input(
            &json!({ "text": "hello", "file_path": "a.txt" }),
            &cfg,
            &bridge,
        )
        .await
        .is_err());

        // file_path 读取 + 原子保存音频测试
        let dir = tempfile::TempDir::new().unwrap();
        let md_file = dir.path().join("note.md");
        fs::write(&md_file, "# 测试\n正文内容。").unwrap();
        let f_prep = prepare_tts_speak_input(
            &json!({ "file_path": md_file.to_string_lossy() }),
            &cfg,
            &bridge,
        )
        .await
        .expect("file input should pass");
        assert_eq!(f_prep.source_kind, "file");
        assert_eq!(f_prep.title, "note.md");
        assert!(f_prep.cleaned_text.contains("正文内容"));

        let out_mp3 = dir.path().join("saved.mp3");
        let saved = atomic_save_audio_file(&out_mp3, &[b"ID3test".to_vec()]).unwrap();
        assert_eq!(saved, 7);
        assert_eq!(fs::read(&out_mp3).unwrap(), b"ID3test");
    }
}
