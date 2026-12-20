//! 原生 Helper/APK 生产 IPC 监听传输层的数据模型定义（对齐 H02.4 / F02）。

use std::path::PathBuf;

/// 原生 IPC 服务端运行参数模型（同时覆盖 Windows 命名管道与 Android 回环/LocalSocket）。
#[derive(Debug, Clone)]
pub struct NativeIpcServerConfig {
    /// 用于校验 C# Helper 或 Android APK 握手的共享随机串。
    pub nonce: String,
    /// Windows 命名管道完整名称（默认 `\\.\pipe\ghosthand-core`）。
    pub windows_pipe_name: String,
    /// Android 端可选 IPC 描述符发布路径（如 `/data/user_de/0/com.ghosthand.agent/ghosthand-ipc.json`）。
    pub android_descriptor_path: Option<PathBuf>,
    /// 单帧最大允许字节数（Windows 4 MiB，Android 320 KiB）。
    pub max_frame_bytes: usize,
}
