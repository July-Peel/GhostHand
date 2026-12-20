//! 平台安装包清单、格式校验与原子发布的数据模型定义（对齐 E01）。

use serde::Serialize;
use thiserror::Error;

/// 支持安装包分发的平台分类枚举模型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallPlatform {
    /// Windows x64 平台安装包目录。
    Windows,
    /// Linux 64 位平台安装包目录。
    Linux,
    /// Android ARM64 平台安装包目录。
    Android,
}

/// 单个预期安装包文件的格式校验规则枚举模型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallFileValidator {
    /// Windows AMD64 PE32+ 可执行文件（非 DLL）。
    WindowsAmd64Pe,
    /// Linux 64 位 ELF（x86_64 或 aarch64）。
    LinuxElf64Any,
    /// Linux/Android 64 位 ARM64 ELF。
    AndroidElf64Arm64,
    /// Android APK（包含非空 `AndroidManifest.xml` 的合法 ZIP）。
    AndroidApk,
    /// Android Magisk/KernelSU 模块 ZIP（包含非空 `module.prop` 的合法 ZIP）。
    AndroidModuleZip,
}

/// 单个平台预期安装包条目的静态规则模型。
#[derive(Debug, Clone, Copy)]
pub struct InstallFileRule {
    /// 允许上传和下载的精确文件名。
    pub name: &'static str,
    /// 该文件在平台清单中是否为必选件。
    pub required: bool,
    /// 下载响应的 MIME 类型。
    pub mime_type: &'static str,
    /// 文件内容格式校验器种类。
    pub validator: InstallFileValidator,
}

/// 安装包清单接口返回的单条文件元数据 DTO 模型。
#[derive(Debug, Clone, Serialize)]
pub struct InstallManifestEntry {
    /// 文件名。
    pub name: String,
    /// 文件字节大小（不存在时为 0）。
    pub size: u64,
    /// 文件 SHA-256 小写十六进制摘要（不存在时为空串）。
    pub sha256: String,
    /// 文件当前是否已上传且可读。
    pub present: bool,
    /// 是否为平台必选安装件。
    pub required: bool,
}

/// 安装包上传、校验与分发错误类型模型。
#[derive(Debug, Error)]
pub enum InstallError {
    /// 上传了当前平台白名单之外的未知文件名。
    #[error("未知或不受支持的安装文件名：{0}")]
    UnknownFile(String),
    /// 文件为空或超出 256 MiB 限制。
    #[error("安装包大小无效或超出 256 MiB 上限。")]
    PayloadTooLarge,
    /// 文件魔数、架构或内部归档结构不满足对应平台格式要求。
    #[error("安装包格式校验失败：{0}")]
    InvalidFormat(&'static str),
    /// 请求的文件尚未上传。
    #[error("请求的安装文件不存在。")]
    NotFound,
    /// 请求的字节范围越界或非法（HTTP 416）。
    #[error("请求的字节范围无效。")]
    RangeNotSatisfiable(u64),
    /// 磁盘读写失败。
    #[error("读写安装文件失败：{0}")]
    Io(#[from] std::io::Error),
}
