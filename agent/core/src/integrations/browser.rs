//! Windows Chrome/Edge 扩展离线包嵌入解包、Native Messaging 注册表维护与 `browser.ext_manage` 参数准备实现。

use serde_json::Value;

pub use crate::integrations::browser_models::{BrowserExtensionStatus, UnpackedBrowserBundle};

/// GhostHand Chrome/Edge 固定扩展 ID。
pub const BROWSER_EXTENSION_ID: &str = "mfbgehccogcjllkhnmhdkhfmbfbgjjnh";

/// GhostHand Native Messaging Host 名称。
pub const BROWSER_HOST_NAME: &str = "com.ghosthand.nativemessage";

/// GhostHand Chrome 扩展来源 URI。
pub const BROWSER_ORIGIN: &str = "chrome-extension://mfbgehccogcjllkhnmhdkhfmbfbgjjnh/";

/// 扩展包版本号（与 `frontend/chrome-extension/manifest.json` 保持一致）。
pub const BROWSER_BUNDLE_VERSION: &str = "1.0.0";

/// 判断命令行首参数是否为 Chrome/Edge 拉起 Native Messaging Host 时的约定参数。
pub fn is_native_messaging_host_args(args: &[String]) -> bool {
    let Some(first) = args.first().map(String::as_str) else {
        return false;
    };
    first == BROWSER_ORIGIN
        || first == "chrome-extension://mfbgehccogcjllkhnmhdkhfmbfbgjjnh"
        || first == "--native-host"
}

/// 为即将转发给 Windows Helper 的 `browser.ext_manage` 调用准备参数：
/// - `install`：自动将内置扩展解包到 `ProgramData\GhostHand\chrome-extension\1.0.0`、写入 Native Messaging 清单及 HKLM 注册表，并注入 `extension_dir`、`manifest_path`、`install_token`；
/// - `uninstall` / `remove` / `open_management` / `close_management`：自动补齐合法的 26 位大写 `install_token`。
pub fn prepare_browser_ext_manage_args(
    args: &mut serde_json::Map<String, Value>,
) -> Result<(), String> {
    let action = args
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let browser = args
        .get("browser")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("chrome")
        .to_ascii_lowercase();
    args.insert("browser".into(), Value::String(browser.clone()));

    let needs_token = matches!(
        action.as_str(),
        "install" | "uninstall" | "remove" | "open_management" | "close_management"
    );
    if needs_token {
        let valid_existing = args
            .get("install_token")
            .and_then(Value::as_str)
            .is_some_and(|t| {
                t.len() == 26
                    && t.bytes()
                        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
            });
        if !valid_existing {
            let token = gh_protocol::new_id().to_ascii_uppercase();
            args.insert("install_token".into(), Value::String(token));
        }
    }

    if action == "install" {
        let bundle = unpack_windows_browser_bundle(&browser)?;
        args.insert(
            "extension_dir".into(),
            Value::String(bundle.extension_dir.to_string_lossy().into_owned()),
        );
        args.insert(
            "manifest_path".into(),
            Value::String(bundle.manifest_path.to_string_lossy().into_owned()),
        );
    }
    Ok(())
}

/// 卸载扩展完成后清理 HKLM NativeMessagingHosts 注册表与不再使用的本地扩展包目录。
pub fn cleanup_after_browser_ext_uninstall(browser: &str) {
    #[cfg(windows)]
    {
        win_bundle::cleanup_browser_host_and_bundle(browser);
    }
    #[cfg(not(windows))]
    {
        let _ = browser;
    }
}

/// 将内置的 `frontend/chrome-extension` 静态资源解包至 `ProgramData\GhostHand\chrome-extension\1.0.0` 并注册 Native Messaging Host。
pub fn unpack_windows_browser_bundle(browser: &str) -> Result<UnpackedBrowserBundle, String> {
    #[cfg(windows)]
    {
        win_bundle::unpack_and_register(browser)
    }
    #[cfg(not(windows))]
    {
        let _ = browser;
        Err("E_CAP_UNSUPPORTED".into())
    }
}

/// Windows 平台 Chrome 扩展包解包落盘与注册表读写实现。
#[cfg(windows)]
mod win_bundle {
    use std::fs;
    use std::os::windows::process::CommandExt;
    use std::path::{Path, PathBuf};

    use serde_json::json;

    use super::{
        UnpackedBrowserBundle, BROWSER_BUNDLE_VERSION, BROWSER_HOST_NAME, BROWSER_ORIGIN,
    };
    use crate::ipc::windows_helper::strip_verbatim_prefix;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    const EMBEDDED_FILES: &[(&str, &[u8])] = &[
        (
            "manifest.json",
            include_bytes!("../../../../frontend/chrome-extension/manifest.json"),
        ),
        (
            "background.js",
            include_bytes!("../../../../frontend/chrome-extension/background.js"),
        ),
        (
            "content-script.js",
            include_bytes!("../../../../frontend/chrome-extension/content-script.js"),
        ),
        (
            "icons/icon16.png",
            include_bytes!("../../../../frontend/chrome-extension/icons/icon16.png"),
        ),
        (
            "icons/icon48.png",
            include_bytes!("../../../../frontend/chrome-extension/icons/icon48.png"),
        ),
        (
            "icons/icon128.png",
            include_bytes!("../../../../frontend/chrome-extension/icons/icon128.png"),
        ),
        (
            "js/html2canvas.js",
            include_bytes!("../../../../frontend/chrome-extension/js/html2canvas.js"),
        ),
        (
            "js/jquery-3.6.0.min.js",
            include_bytes!("../../../../frontend/chrome-extension/js/jquery-3.6.0.min.js"),
        ),
    ];

    /// 计算受控扩展根目录 `C:\ProgramData\GhostHand\chrome-extension`。
    fn bundle_root() -> PathBuf {
        let base = std::env::var("ProgramData").unwrap_or_else(|_| r"C:\ProgramData".into());
        PathBuf::from(base).join("GhostHand").join("chrome-extension")
    }

    /// 原子覆盖写入单个扩展资源文件（内容未变化时跳过磁盘写入）。
    fn write_file_if_changed(path: &Path, content: &[u8]) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("create dir {}: {e}", parent.display()))?;
        }
        if fs::read(path).ok().as_deref() == Some(content) {
            return Ok(());
        }
        fs::write(path, content).map_err(|e| format!("write {}: {e}", path.display()))
    }

    /// 计算浏览器对应的 NativeMessagingHosts 注册表路径。
    fn registry_subkey(browser: &str) -> String {
        let vendor = if browser.eq_ignore_ascii_case("edge") {
            r"Microsoft\Edge"
        } else {
            r"Google\Chrome"
        };
        format!(r"HKLM\SOFTWARE\{vendor}\NativeMessagingHosts\{BROWSER_HOST_NAME}")
    }

    /// 解包全部扩展文件、写出 Native Messaging 清单并写入 64/32 位 HKLM 注册表。
    pub fn unpack_and_register(browser: &str) -> Result<UnpackedBrowserBundle, String> {
        let root = bundle_root();
        let ext_dir = root.join(BROWSER_BUNDLE_VERSION);
        fs::create_dir_all(&ext_dir)
            .map_err(|e| format!("failed to create browser extension dir: {e}"))?;

        for (rel, bytes) in EMBEDDED_FILES {
            let dest = ext_dir.join(rel.replace('/', r"\"));
            write_file_if_changed(&dest, bytes)?;
        }

        let core_exe = std::env::current_exe()
            .map(|p| strip_verbatim_prefix(&p))
            .map_err(|e| format!("resolve current exe: {e}"))?;
        let manifest_json = serde_json::to_vec_pretty(&json!({
            "name": BROWSER_HOST_NAME,
            "description": "GhostHand Native Messaging Host",
            "path": core_exe.to_string_lossy(),
            "type": "stdio",
            "allowed_origins": [BROWSER_ORIGIN]
        }))
        .map_err(|e| format!("serialize native messaging manifest: {e}"))?;
        let manifest_path = root.join(format!("{BROWSER_HOST_NAME}.json"));
        write_file_if_changed(&manifest_path, &manifest_json)?;

        let key = registry_subkey(browser);
        let manifest_str = manifest_path.to_string_lossy().into_owned();
        for view in ["/reg:64", "/reg:32"] {
            let _ = std::process::Command::new("reg.exe")
                .args(["add", &key, "/ve", "/t", "REG_SZ", "/d", &manifest_str, "/f", view])
                .creation_flags(CREATE_NO_WINDOW)
                .output();
        }

        Ok(UnpackedBrowserBundle {
            extension_dir: ext_dir,
            manifest_path,
        })
    }

    /// 清理 HKLM 注册表项并删除本地扩展解包目录。
    pub fn cleanup_browser_host_and_bundle(browser: &str) {
        let key = registry_subkey(browser);
        for view in ["/reg:64", "/reg:32"] {
            let _ = std::process::Command::new("reg.exe")
                .args(["delete", &key, "/f", view])
                .creation_flags(CREATE_NO_WINDOW)
                .output();
        }
        let root = bundle_root();
        if root.is_dir() {
            let _ = fs::remove_dir_all(&root);
        }
    }
}
