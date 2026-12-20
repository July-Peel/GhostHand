//! Core 本地文件系统、进程与脚本工具执行结果及结构化进程条目的数据模型定义（对齐 Doc 08 第 7 节）。

use serde::Serialize;

/// 本地受限命令执行的结构化输出模型（含退出码、截断标记与执行耗时）。
#[derive(Debug, Clone)]
pub struct LocalExecOutput {
    /// 子进程退出码（超时或异常终止时为 -1）。
    pub exit_code: i32,
    /// 受限长度标准输出文本。
    pub stdout: String,
    /// 受限长度标准错误文本。
    pub stderr: String,
    /// 是否因超过 `timeout_sec` 被强杀整个进程树。
    pub timed_out: bool,
    /// 输出是否因超过字节上限被截断。
    pub truncated: bool,
    /// 命令实际执行耗时（毫秒）。
    pub elapsed_ms: u64,
}

/// 跨平台统一的结构化进程摘要条目模型（支持按 CPU、内存、PID 与名称排序）。
#[derive(Debug, Clone, Serialize)]
pub struct ProcessEntry {
    /// 进程 ID。
    pub pid: u64,
    /// 父进程 ID（不可读取时为 `None`）。
    pub ppid: Option<u64>,
    /// 进程镜像名。
    pub name: String,
    /// 进程命令行摘要（无权限读取时为 `None`）。
    pub command: Option<String>,
    /// 所属用户名（无权限读取时为 `None`）。
    pub user: Option<String>,
    /// CPU 占用百分比（不可读取时为 `None`）。
    pub cpu_pct: Option<f64>,
    /// 常驻内存占用字节数（不可读取时为 `None`）。
    pub memory_bytes: Option<u64>,
    /// 进程状态文本（不可读取时为 `None`）。
    pub status: Option<String>,
}
