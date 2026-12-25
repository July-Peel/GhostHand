//! 基于 Boa ES2023+ 引擎的受限 JS 沙箱虚拟机模型定义（对齐 H02.6 / Go 1.0 `musicsource`）。

use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};
use std::rc::Rc;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Instant;

use boa_engine::object::JsObject;
use boa_engine::Context;
use gh_protocol::{MusicPlatformCaps, MusicUpdateAlert};
use serde_json::Value;

/// 沙箱事件循环中登记的定时器元数据模型（JS 回调本体托管在 Boa GC 闭包内）。
#[derive(Debug, Clone)]
pub struct VmTimerEntry {
    /// 定时器唯一数值句柄。
    pub id: u64,
    /// 下一次到期触发的墙钟时刻。
    pub due_at: Instant,
    /// 周期重复间隔（`None` 表示单次 `setTimeout`，`Some(ms)` 表示 `setInterval`）。
    pub interval_ms: Option<u64>,
    /// 已触发次数（`setInterval` 最多触发 8 次，防止长驻周期泄漏，对齐 Go 1.0 `sandbox.go`）。
    pub fired_count: u8,
    /// 是否已被 `clearTimeout`/`clearInterval` 取消。
    pub cancelled: bool,
}

/// `lx.request(url, opts, cb)` 发起的一次受限 HTTP 响应描述模型。
#[derive(Debug, Clone)]
pub struct VmHttpResponse {
    /// HTTP 状态码。
    pub status_code: u16,
    /// 响应头表（全小写键名）。
    pub headers: BTreeMap<String, String>,
    /// 响应正文（自动尝试 JSON 解析，失败则保留字符串）。
    pub body: Value,
    /// 原始响应字节，供 `resp.raw` / `Response.arrayBuffer()` 与二进制脚本逻辑使用。
    pub body_bytes: Vec<u8>,
}

/// 沙箱事件循环中待执行的受限 HTTP 请求元数据（JS 回调本体托管在 Boa GC 闭包内）。
#[derive(Debug, Clone)]
pub struct PendingHttpRequest {
    pub id: u64,
    pub url: String,
    pub method: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
    pub max_redirects: Option<usize>,
    pub timeout_ms: Option<u64>,
    pub cancelled: bool,
}

/// 由 Rust 原生桥接闭包共享的纯 Rust 状态（零 Boa GC 指针，确保绝对内存安全）。
pub(crate) struct SharedHostState {
    pub deadline: Instant,
    pub interrupted: Arc<AtomicBool>,
    pub console: Vec<String>,
    pub inited_sources: BTreeMap<String, MusicPlatformCaps>,
    pub init_error: Option<String>,
    pub update_alert: Option<MusicUpdateAlert>,
    pub alert_deadline: Option<Instant>,
    pub has_request_handler: bool,
    pub max_timers: usize,
    pub max_http_calls: usize,
    pub http_calls_used: usize,
    pub next_timer_id: u64,
    pub next_http_id: u64,
    pub timers: Vec<VmTimerEntry>,
    pub pending_http: VecDeque<PendingHttpRequest>,
    pub draining: bool,
}

/// 单次受限 Boa JS 沙箱执行上下文（具备循环上限、递归上限、墙钟超时与原子中断保护）。
pub struct JsVmContext {
    pub(crate) engine: Context,
    pub(crate) trampoline: Option<JsObject>,
    pub(crate) state: Rc<RefCell<SharedHostState>>,
    pub(crate) environment: String,
    /// 硬墙钟截止时刻（同步镜像到 `state.deadline`）。
    pub deadline: Instant,
    /// 外部可随时置位的原子中断标志。
    pub interrupted: Arc<AtomicBool>,
    /// 受限捕获的 `console.log/warn/error` 日志行（最多 64 条）。
    pub console: Vec<String>,
    /// 脚本调用 `lx.send(EVENT_NAMES.inited, ...)` 上报的真实音源能力表。
    pub inited_sources: BTreeMap<String, MusicPlatformCaps>,
    /// 脚本调用 `lx.send(EVENT_NAMES.updateAlert, ...)` 上报的更新提示。
    pub update_alert: Option<MusicUpdateAlert>,
    /// 是否已通过 `lx.on(EVENT_NAMES.request, ...)` 注册请求处理器。
    pub has_handler: bool,
    /// 当前活跃定时器快照（脚本退出清理后为空）。
    pub timers: Vec<VmTimerEntry>,
}
