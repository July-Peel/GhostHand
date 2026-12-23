//! Go 1.0 全参数兼容的 TTS 输入解析、Markdown 朗读清理与音频原子保存实现（对齐 Doc 08 第 9 节）。

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use gh_protocol::TtsConfigSyncPayload;
use serde_json::{json, Value};

use crate::audio::tts_prep_models::TtsSpeakInput;
use crate::ipc::NativeHelperBridge;

/// Go 1.0 `proto/audio_mcp.go` 规定的单次朗读最大字符数（50,000 字）。
pub const MAX_TTS_TEXT_CHARS: usize = 50_000;
/// `file_path` 读取的最大原始文件字节数（2 MiB）。
const MAX_TTS_FILE_BYTES: usize = 2 << 20;

/// 清理 Markdown 语法噪声（代码块、链接 URL、标题 `#`、引用符与强调符号），生成自然可朗读文本。
pub fn clean_markdown_for_speech(raw: &str) -> String {
    use regex::Regex;
    use std::sync::LazyLock;
    static HEADING: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?m)^ {0,3}(?:#{1,6}[ \t]+|>[ \t]*|[-*+][ \t]+|[0-9]+\.[ \t]+)").unwrap()
    });
    static LINK: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"!?\[([^\]]*)\]\([^)]+\)").unwrap());
    static URL: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"https?://[^\s）。，；！？<>]+").unwrap());
    let mut out = String::with_capacity(raw.len());
    let mut fence = None;
    for line in raw.lines() {
        let trimmed = line.trim_start_matches(' ');
        if line.len() - trimmed.len() <= 3 {
            if let Some(marker @ ('~' | '\x60')) = trimmed.chars().next() {
                let width = trimmed.len() - trimmed.trim_start_matches(marker).len();
                match fence {
                    None if width >= 3 => {
                        fence = Some((marker, width));
                        out.push('\n');
                        continue;
                    }
                    Some((m, n))
                        if m == marker && width >= n && trimmed[width..].trim().is_empty() =>
                    {
                        fence = None;
                        continue;
                    }
                    _ => {}
                }
            }
        }
        if fence.is_none() {
            out.push_str(line);
            out.push('\n');
        }
    }
    let text = HEADING.replace_all(&out, "");
    let text = LINK.replace_all(&text, "$1");
    URL.replace_all(&text, "链接")
        .replace("**", "")
        .replace("__", "")
        .replace("~~", "")
        .replace('\x60', "")
        .trim()
        .to_owned()
}

fn speech_path(raw: &str) -> Option<PathBuf> {
    let path = PathBuf::from(raw.trim());
    if !path.is_absolute()
        || raw.contains('\0')
        || raw.trim().starts_with("//")
        || raw.trim().starts_with('\\')
        || path
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return None;
    }
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        if !matches!(path.components().next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_)))
            || path.components().any(
                |c| matches!(c, Component::Normal(name) if name.to_string_lossy().contains(':')),
            )
        {
            return None;
        }
    }
    #[cfg(any(target_os = "android", all(target_os = "linux", feature = "android-module")))]
    let path = if let Ok(relative) = path.strip_prefix("/sdcard") {
        fs::canonicalize("/sdcard").ok()?.join(relative)
    } else {
        path
    };
    (!path.ancestors().any(Path::is_symlink)).then_some(path)
}

fn valid_mp3_target(path: &Path) -> bool {
    path.is_absolute()
        && !path.ancestors().any(Path::is_symlink)
        && path
            .extension()
            .and_then(|v| v.to_str())
            .is_some_and(|v| v.eq_ignore_ascii_case("mp3"))
        && !path
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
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

    let (source_kind, raw_text, default_title) = if has_text {
        (
            "text".to_owned(),
            args["text"].as_str().unwrap_or_default().to_owned(),
            String::new(),
        )
    } else if has_file {
        let raw_path = args["file_path"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.contains('\0'))
            .ok_or("E_TOOL_ARGUMENTS")?;
        let path = speech_path(raw_path).ok_or("E_TTS_FILE_UNREADABLE")?;
        let extension = path
            .extension()
            .and_then(|v| v.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let unreadable = "E_TTS_FILE_UNREADABLE";
        if !path.is_absolute()
            || path.ancestors().any(Path::is_symlink)
            || !matches!(
                extension.as_str(),
                "txt" | "md" | "markdown" | "log" | "csv"
            )
            || !path.is_file()
        {
            return Err(unreadable);
        }
        let mut bytes = Vec::new();
        fs::File::open(&path)
            .and_then(|file| {
                file.take((MAX_TTS_FILE_BYTES + 1) as u64)
                    .read_to_end(&mut bytes)
            })
            .map_err(|_| unreadable)?;
        if bytes.len() > MAX_TTS_FILE_BYTES || bytes.contains(&0) {
            return Err(unreadable);
        }
        let content = match std::str::from_utf8(&bytes) {
            Ok(text) => text.trim_start_matches('\u{feff}').to_owned(),
            Err(_) => encoding_rs::GBK
                .decode_without_bom_handling_and_without_replacement(&bytes)
                .ok_or(unreadable)?
                .into_owned(),
        };
        let fname = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_owned();
        ("file".to_owned(), content, fname)
    } else {
        if native.snapshot().helper_state != "ready" {
            return Err("E_HELPER_UNAVAILABLE");
        }
        // 对齐 Go `speechText`：经 Helper `audio.clipboard` 读取桌面会话剪贴板文本。
        let reply = native
            .call_method("audio.clipboard", json!({}), Duration::from_secs(10))
            .await
            .map_err(|_| "E_TTS_FILE_UNREADABLE")?;
        // Helper `audio.*` 回复是 `{data: ...}` 封装（对齐 Go `audioRPCOn` 取 `reply.Data`）。
        let reply = reply.get("data").cloned().unwrap_or(reply);
        let clip_text = match &reply {
            Value::String(text) => text.clone(),
            other => other
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
        };
        if clip_text.trim().is_empty() {
            return Err("E_TOOL_ARGUMENTS");
        }
        ("clipboard".to_owned(), clip_text, "剪贴板".into())
    };

    let clean_md = args
        .get("clean_markdown")
        .and_then(Value::as_bool)
        .unwrap_or(true);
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
        .unwrap_or_else(|| {
            if settings.marquee_mode.is_empty() {
                "flash_then_banner"
            } else {
                &settings.marquee_mode
            }
        });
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
            let p = speech_path(trimmed).ok_or("E_TOOL_ARGUMENTS")?;
            if !valid_mp3_target(&p) {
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
        .map(|s| s.chars().take(120).collect::<String>())
        .unwrap_or_else(|| {
            if default_title.is_empty() {
                "语音朗读".to_owned()
            } else {
                default_title
            }
        });

    let chunks = gh_tts::split_tts_chunks(&cleaned_text, 300);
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
            .filter(|s|!s.is_empty())
            .unwrap_or("default")
            .to_owned(),
        music_policy: policy.to_owned(),
        volume_pct: volume as i32,
        marquee_mode: marquee_mode.to_owned(),
        save_audio_path,
    })
}

/// 将合成后的多段 MP3 音频原子保存到 `save_audio_path`（通过同目录临时文件落盘并替换）。
pub fn atomic_save_audio_file(path: &Path, chunks: &[Vec<u8>]) -> Result<u64, &'static str> {
    save_audio_chunks(path, chunks, |temp, target| {
        fs::rename(temp, target).map_err(|_| "E_FS_IO")
    })
}

pub(super) fn save_audio_chunks<T: AsRef<[u8]>>(
    path: &Path,
    chunks: &[T],
    publish: impl FnOnce(&Path, &Path) -> Result<(), &'static str>,
) -> Result<u64, &'static str> {
    if !valid_mp3_target(path) || chunks.is_empty() || chunks.iter().any(|c| c.as_ref().is_empty())
    {
        return Err("E_TOOL_ARGUMENTS");
    }
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent).map_err(|_| "E_FS_IO")?;
    }
    let tmp = path.with_extension(format!("mp3.{}.tmp", gh_protocol::new_id()));
    let mut total: u64 = 0;
    let mut options = fs::OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut f = options.open(&tmp).map_err(|_| "E_FS_IO")?;
    let write_res = (|| -> std::io::Result<()> {
        for chunk in chunks {
            let bytes = chunk.as_ref();
            total += bytes.len() as u64;
            if total > 128 << 20 {
                return Err(std::io::Error::from(std::io::ErrorKind::InvalidData));
            }
            f.write_all(bytes)?;
        }
        f.sync_all()?;
        Ok(())
    })();
    drop(f);
    if write_res.is_err() || !valid_mp3_target(path) {
        let _ = fs::remove_file(&tmp);
        return Err("E_FS_IO");
    }
    if let Err(code) = publish(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(code);
    }
    Ok(total)
}

impl super::CoreAudioRuntime {
    /// Write without holding the player lock. A stop or replacement invalidates the
    /// session before the final rename, even when disk I/O is already in progress.
    pub(super) async fn publish_speech<T: AsRef<[u8]> + Send + 'static>(
        self: &Arc<Self>,
        id: &str,
        path: PathBuf,
        chunks: Vec<T>,
    ) -> Result<(), &'static str> {
        let audio = Arc::clone(self);
        let id = id.to_owned();
        tokio::task::spawn_blocking(move || {
            save_audio_chunks(&path, &chunks, |temp, target| {
                let outcome = audio.speech_outcome.lock().expect("speech outcome");
                if !outcome
                    .as_ref()
                    .is_some_and(|v| v["session_id"].as_str() == Some(id.as_str()))
                {
                    return Err("E_CANCELLED");
                }
                fs::rename(temp, target).map_err(|_| "E_FS_IO")
            })
            .map(|_| ())
        })
        .await
        .map_err(|_| "E_FS_IO")?
    }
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
        assert!(!cleaned.contains("fn main"));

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
