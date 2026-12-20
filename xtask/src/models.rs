//! Rust `xtask` 构建与 Android 模块打包工具的数据模型定义（替代旧版 `scripts/build-android.go`）。

use std::path::PathBuf;

use serde::Serialize;

/// Android 2.0 发布包构建参数模型（收集 Rust Core、Kotlin Gradle APK 与模块资源，禁止调用 Go 构建）。
#[derive(Debug, Clone)]
pub struct AndroidBuildOptions {
    /// 仓库根目录路径。
    pub repo_root: PathBuf,
    /// Rust 交叉编译目标三元组（默认 `aarch64-unknown-linux-musl`）。
    pub rust_target: String,
    /// 输出产物目录（默认 `dist/android`）。
    pub output_dir: PathBuf,
    /// 是否跳过 Gradle APK 构建（仅核对已有 APK 或用于离线预检）。
    pub skip_gradle: bool,
    /// 仅打印计划与路径校验，不执行实际外部编译命令。
    pub dry_run: bool,
}

/// 打包完成后生成的单个产物摘要清单条目模型。
#[derive(Debug, Clone, Serialize)]
pub struct PackagedArtifactSummary {
    /// 产物文件名（如 `ghosthand-core` / `GhostHand.apk` / `ghosthand-module.zip`）。
    pub name: String,
    /// 产物字节长度。
    pub size: u64,
    /// 产物小写十六进制 SHA-256 摘要。
    pub sha256: String,
    /// 目标架构说明。
    pub arch: String,
}
