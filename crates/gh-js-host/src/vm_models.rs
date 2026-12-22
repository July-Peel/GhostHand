//! 可中断纯 Rust JS 沙箱虚拟机的数据模型、运行时值类型与控制流信号定义（对齐 H02.6）。

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Instant;

use gh_protocol::MusicPlatformCaps;
use serde_json::Value;

/// 沙箱事件循环中登记的定时器条目模型（支持 `setTimeout` 与 `setInterval` 及取消清理）。
#[derive(Debug, Clone)]
pub struct VmTimerEntry {
    /// 定时器唯一数值句柄。
    pub id: u64,
    /// 下一次到期触发的墙钟时刻。
    pub due_at: Instant,
    /// 周期重复间隔（`None` 表示单次 `setTimeout`，`Some(ms)` 表示 `setInterval`）。
    pub interval_ms: Option<u64>,
    /// 到期后执行的回调函数值。
    pub callback: JsVal,
    /// 登记定时器时捕获的外层局部词法变量快照（支持异步 `Promise` 回调）。
    pub captured: HashMap<String, JsVal>,
    /// 是否已被 `clearTimeout`/`clearInterval` 取消。
    pub cancelled: bool,
}

/// 沙箱 JS 运行时支持的动态值类型模型。
#[derive(Debug, Clone)]
pub enum JsVal {
    /// JavaScript `undefined`。
    Undefined,
    /// JavaScript `null`。
    Null,
    /// 布尔值。
    Bool(bool),
    /// IEEE-754 双精度浮点数。
    Number(f64),
    /// UTF-8 字符串。
    Str(String),
    /// 受限二进制缓冲区（对应 `Buffer`）。
    Bytes(Vec<u8>),
    /// 动态数组。
    Array(Vec<JsVal>),
    /// 键值映射对象。
    Object(BTreeMap<String, JsVal>),
    /// 用户定义函数或箭头函数闭包。
    Func(JsFunction),
    /// 原生宿主内置方法标识。
    NativeFn(String),
    /// 已就绪或被拒绝的轻量级 Promise 包装。
    Promise {
        /// 是否已完成（`false` 表示 rejected）。
        resolved: bool,
        /// 承载的结果值或错误值。
        value: Box<JsVal>,
    },
}

/// 沙箱内用户定义函数（普通函数 / 箭头函数 / async 函数）模型。
#[derive(Debug, Clone)]
pub struct JsFunction {
    /// 形参名称列表（支持简单参数与对象解构参数名）。
    pub params: Vec<String>,
    /// 函数体原始源码切片或表达式文本。
    pub body_src: String,
    /// 函数体是否为单表达式箭头体（隐式 `return`）。
    pub is_expr_body: bool,
    /// 是否声明为 `async`。
    pub is_async: bool,
}

/// 沙箱虚拟机词法记号模型。
#[derive(Debug, Clone, PartialEq)]
pub enum VmToken {
    /// 标识符或关键字。
    Ident(String),
    /// 数值字面量。
    Number(f64),
    /// 字符串字面量。
    Str(String),
    /// 模板字符串原始文本（待内插 `${...}` 求值）。
    Template(String),
    /// 标点或运算符（如 `{`, `}`, `=>`, `===`, `?.` 等）。
    Punct(String),
    /// 输入结束标记。
    Eof,
}

/// 语句求值后的控制流信号模型。
#[derive(Debug, Clone)]
pub enum VmFlow {
    /// 正常顺序执行结束，携带最后表达式值。
    Normal(JsVal),
    /// 遇到 `return` 语句。
    Return(JsVal),
    /// 遇到 `break` 语句。
    Break,
    /// 遇到 `continue` 语句。
    Continue,
    /// 遇到 `throw` 异常。
    Throw(JsVal),
}

/// `lx.request(url, opts, cb)` 发起的一次受限 HTTP 回调描述模型。
#[derive(Debug, Clone)]
pub struct VmHttpResponse {
    /// HTTP 状态码。
    pub status_code: u16,
    /// 响应头表。
    pub headers: BTreeMap<String, String>,
    /// 响应正文（自动尝试 JSON 解析，失败则保留字符串）。
    pub body: Value,
    /// 原始响应字节，供 `Response.arrayBuffer()` 与二进制脚本逻辑使用。
    pub body_bytes: Vec<u8>,
}

pub(crate) struct PendingHttp {
    pub id:u64,
    pub url:String,
    pub options:JsVal,
    pub callback:JsVal,
    pub captured:HashMap<String,JsVal>,
    pub cancelled:bool,
}

/// 单次受限沙箱虚拟机执行上下文模型（具备硬步数预算、墙钟超时与外部原子中断标志）。
pub struct JsVmContext {
    pub(crate) pending_http:VecDeque<PendingHttp>,
    /// 词法作用域栈（索引 0 为全局作用域）。
    pub scopes: Vec<HashMap<String, JsVal>>,
    /// 已执行指令步数计数器。
    pub step_count: u64,
    /// 硬步数上限（防死循环与 CPU 耗尽）。
    pub max_steps: u64,
    /// 硬墙钟截止时刻。
    pub deadline: Instant,
    /// 外部可随时置位的原子中断标志。
    pub interrupted: Arc<AtomicBool>,
    /// 受限捕获的 `console.log/warn/error` 日志行（最多 64 条）。
    pub console: Vec<String>,
    /// 脚本调用 `lx.send(EVENT_NAMES.inited, ...)` 上报的真实音源能力表。
    pub update_alert: Option<gh_protocol::MusicUpdateAlert>,
    pub alert_deadline: Option<Instant>,
    pub max_timers: usize,
    pub inited_sources: BTreeMap<String, MusicPlatformCaps>,
    /// 脚本调用 `lx.on(EVENT_NAMES.request, handler)` 注册的动态请求处理器。
    pub request_handler: Option<JsFunction>,
    pub(crate) handler_scope:HashMap<String,JsVal>,
    /// 当前调用递归深度（防止栈溢出）。
    pub call_depth: usize,
    /// 微任务队列（`queueMicrotask` 在当前同步任务结束后、下一个 timer 前优先排空，附带词法捕获）。
    pub microtasks: VecDeque<(JsVal, HashMap<String, JsVal>)>,
    /// 活跃定时器列表（按到期时间调度，脚本退出或取消时统一释放）。
    pub timers: Vec<VmTimerEntry>,
    /// 单调递增定时器句柄计数器。
    pub next_timer_id: u64,
    /// 本次脚本运行代号（用于隔离和清理延迟回调）。
    pub script_generation: u64,
}
