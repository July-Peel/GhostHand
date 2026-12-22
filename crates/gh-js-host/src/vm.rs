//! 可中断纯 Rust 受限 JS 沙箱虚拟机实现：支持变量/函数/对象/数组/控制流/Promise/Buffer/Crypto/Zlib 与 `globalThis.lx` 全套 API（对齐 H02.6）。

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::engine::general_purpose::STANDARD as BASE64_STD;
use base64::Engine as _;
use gh_protocol::MusicPlatformCaps;
use rand::RngCore;
use serde_json::{json, Value};

use crate::limits::JsExecutionLimits;
use crate::network::ScriptNetworkPolicy;
use crate::polyfill::{buffer_from, buffer_to_string, sha256_hex_bytes, zlib_deflate, zlib_inflate};
use crate::rsa_crypto::rsa_public_encrypt;
use crate::runtime::{JsHostError, LxUrlRequest};
use crate::vm_models::{JsFunction, JsVal, JsVmContext, VmFlow, VmHttpResponse, VmTimerEntry, VmToken};

/// 沙箱内允许的最大函数嵌套调用深度，防止恶意递归导致栈溢出。
const MAX_CALL_DEPTH: usize = 48;
/// 单次沙箱调用允许的最大 `lx.request` 外网请求数。
const MAX_HTTP_CALLS: usize = 6;

/// 宿主提供给 `lx.request` 的同步桥接回调类型（由外层异步执行器或离线桩驱动）。
pub type HostHttpBridge<'a> =
    &'a mut dyn FnMut(&str, &str, &[(String, String)], Option<&[u8]>) -> Result<VmHttpResponse, String>;

impl JsVal {
    /// 将 JS 值按 ECMAScript 规则判定真假。
    pub fn is_truthy(&self) -> bool {
        match self {
            JsVal::Undefined | JsVal::Null => false,
            JsVal::Bool(b) => *b,
            JsVal::Number(n) => *n != 0.0 && !n.is_nan(),
            JsVal::Str(s) => !s.is_empty(),
            JsVal::Bytes(b) => !b.is_empty(),
            _ => true,
        }
    }

    /// 将 JS 值转换为可读字符串。
    pub fn to_js_string(&self) -> String {
        match self {
            JsVal::Undefined => "undefined".into(),
            JsVal::Null => "null".into(),
            JsVal::Bool(b) => b.to_string(),
            JsVal::Number(n) => {
                if n.fract() == 0.0 && n.abs() < 1e15 {
                    format!("{}", *n as i64)
                } else {
                    n.to_string()
                }
            }
            JsVal::Str(s) => s.clone(),
            JsVal::Bytes(b) => String::from_utf8_lossy(b).into_owned(),
            JsVal::Array(a) => a
                .iter()
                .map(|v| v.to_js_string())
                .collect::<Vec<_>>()
                .join(","),
            JsVal::Object(_) => "[object Object]".into(),
            JsVal::Func(_) | JsVal::NativeFn(_) => "[Function]".into(),
            JsVal::Promise { value, .. } => value.to_js_string(),
        }
    }

    /// 将 JS 值转换为浮点数。
    pub fn to_number(&self) -> f64 {
        match self {
            JsVal::Number(n) => *n,
            JsVal::Bool(b) => if *b { 1.0 } else { 0.0 },
            JsVal::Null => 0.0,
            JsVal::Str(s) => s.trim().parse::<f64>().unwrap_or(f64::NAN),
            _ => f64::NAN,
        }
    }

    /// 将 `JsVal` 转换为 `serde_json::Value` 以便与宿主协议交换。
    pub fn to_json(&self) -> Value {
        match self {
            JsVal::Undefined | JsVal::Null => Value::Null,
            JsVal::Bool(b) => Value::Bool(*b),
            JsVal::Number(n) => {
                if n.fract() == 0.0 && *n >= i64::MIN as f64 && *n <= i64::MAX as f64 {
                    json!(*n as i64)
                } else {
                    json!(*n)
                }
            }
            JsVal::Str(s) => Value::String(s.clone()),
            JsVal::Bytes(b) => Value::String(BASE64_STD.encode(b)),
            JsVal::Array(arr) => Value::Array(arr.iter().map(JsVal::to_json).collect()),
            JsVal::Object(map) => {
                let mut obj = serde_json::Map::new();
                for (k, v) in map {
                    if !matches!(v, JsVal::Undefined | JsVal::Func(_) | JsVal::NativeFn(_)) {
                        obj.insert(k.clone(), v.to_json());
                    }
                }
                Value::Object(obj)
            }
            JsVal::Promise { value, .. } => value.to_json(),
            JsVal::Func(_) | JsVal::NativeFn(_) => Value::Null,
        }
    }

    /// 从 `serde_json::Value` 构造 `JsVal`。
    pub fn from_json(v: &Value) -> Self {
        match v {
            Value::Null => JsVal::Null,
            Value::Bool(b) => JsVal::Bool(*b),
            Value::Number(n) => JsVal::Number(n.as_f64().unwrap_or(0.0)),
            Value::String(s) => JsVal::Str(s.clone()),
            Value::Array(arr) => JsVal::Array(arr.iter().map(JsVal::from_json).collect()),
            Value::Object(map) => {
                let mut out = BTreeMap::new();
                for (k, val) in map {
                    out.insert(k.clone(), JsVal::from_json(val));
                }
                JsVal::Object(out)
            }
        }
    }
}

impl JsVmContext {
    /// 创建一个受限步数、墙钟与中断标志保护的新沙箱虚拟机上下文，并注入 `globalThis.lx` 与内置对象。
    pub fn new(limits: &JsExecutionLimits, interrupted: Arc<AtomicBool>) -> Self {
        let mut global = HashMap::new();

        // 注入 `lx` / `globalThis.lx` 全套受限 API。
        let mut event_names = BTreeMap::new();
        event_names.insert("inited".into(), JsVal::Str("inited".into()));
        event_names.insert("request".into(), JsVal::Str("request".into()));
        event_names.insert("updateAlert".into(), JsVal::Str("updateAlert".into()));
        event_names.insert("musicUrl".into(), JsVal::Str("musicUrl".into()));
        event_names.insert("lyric".into(), JsVal::Str("lyric".into()));
        event_names.insert("pic".into(), JsVal::Str("pic".into()));

        let mut crypto_obj = BTreeMap::new();
        crypto_obj.insert("md5".into(), JsVal::NativeFn("crypto.md5".into()));
        crypto_obj.insert("sha256".into(), JsVal::NativeFn("crypto.sha256".into()));
        crypto_obj.insert(
            "randomBytes".into(),
            JsVal::NativeFn("crypto.randomBytes".into()),
        );
        crypto_obj.insert(
            "aesEncrypt".into(),
            JsVal::NativeFn("crypto.aesEncrypt".into()),
        );
        crypto_obj.insert(
            "rsaEncrypt".into(),
            JsVal::NativeFn("crypto.rsaEncrypt".into()),
        );

        let mut buf_utils = BTreeMap::new();
        buf_utils.insert("from".into(), JsVal::NativeFn("buffer.from".into()));
        buf_utils.insert("alloc".into(), JsVal::NativeFn("buffer.alloc".into()));
        buf_utils.insert("concat".into(), JsVal::NativeFn("buffer.concat".into()));
        buf_utils.insert("isBuffer".into(), JsVal::NativeFn("buffer.isBuffer".into()));
        buf_utils.insert(
            "bufToString".into(),
            JsVal::NativeFn("buffer.bufToString".into()),
        );

        let mut zlib_obj = BTreeMap::new();
        zlib_obj.insert("deflate".into(), JsVal::NativeFn("zlib.deflate".into()));
        zlib_obj.insert("inflate".into(), JsVal::NativeFn("zlib.inflate".into()));

        let mut utils_obj = BTreeMap::new();
        utils_obj.insert("crypto".into(), JsVal::Object(crypto_obj));
        utils_obj.insert("buffer".into(), JsVal::Object(buf_utils.clone()));
        utils_obj.insert("zlib".into(), JsVal::Object(zlib_obj));

        let mut lx_obj = BTreeMap::new();
        lx_obj.insert("EVENT_NAMES".into(), JsVal::Object(event_names));
        lx_obj.insert("on".into(), JsVal::NativeFn("lx.on".into()));
        lx_obj.insert("send".into(), JsVal::NativeFn("lx.send".into()));
        lx_obj.insert("request".into(), JsVal::NativeFn("lx.request".into()));
        lx_obj.insert("utils".into(), JsVal::Object(utils_obj));
        lx_obj.insert("version".into(), JsVal::Str("2.0.0".into()));
        let environment = if cfg!(target_os="android") {"mobile"} else {"desktop"};
        lx_obj.insert("env".into(), JsVal::Str(environment.into()));

        let mut global_this = BTreeMap::new();
        global_this.insert("lx".into(), JsVal::Object(lx_obj.clone()));

        let mut console_obj = BTreeMap::new();
        console_obj.insert("log".into(), JsVal::NativeFn("console.log".into()));
        console_obj.insert("warn".into(), JsVal::NativeFn("console.warn".into()));
        console_obj.insert("error".into(), JsVal::NativeFn("console.error".into()));
        console_obj.insert("info".into(), JsVal::NativeFn("console.info".into()));
        console_obj.insert("debug".into(), JsVal::NativeFn("console.debug".into()));
        console_obj.insert("group".into(), JsVal::NativeFn("console.group".into()));
        console_obj.insert("table".into(), JsVal::NativeFn("console.table".into()));
        console_obj.insert("dir".into(), JsVal::NativeFn("console.dir".into()));
        console_obj.insert("trace".into(), JsVal::NativeFn("console.trace".into()));
        console_obj.insert("assert".into(), JsVal::NativeFn("console.assert".into()));

        let mut json_obj = BTreeMap::new();
        json_obj.insert("stringify".into(), JsVal::NativeFn("JSON.stringify".into()));
        json_obj.insert("parse".into(), JsVal::NativeFn("JSON.parse".into()));

        let mut promise_obj = BTreeMap::new();
        promise_obj.insert("resolve".into(), JsVal::NativeFn("Promise.resolve".into()));
        promise_obj.insert("reject".into(), JsVal::NativeFn("Promise.reject".into()));
        promise_obj.insert("any".into(), JsVal::NativeFn("Promise.any".into()));

        let mut math_obj = BTreeMap::new();
        math_obj.insert("floor".into(), JsVal::NativeFn("Math.floor".into()));
        math_obj.insert("ceil".into(), JsVal::NativeFn("Math.ceil".into()));
        math_obj.insert("round".into(), JsVal::NativeFn("Math.round".into()));
        math_obj.insert("abs".into(), JsVal::NativeFn("Math.abs".into()));
        math_obj.insert("random".into(), JsVal::NativeFn("Math.random".into()));

        let mut date_obj = BTreeMap::new();
        date_obj.insert("now".into(), JsVal::NativeFn("Date.now".into()));

        let mut object_obj = BTreeMap::new();
        object_obj.insert("keys".into(), JsVal::NativeFn("Object.keys".into()));
        object_obj.insert("values".into(), JsVal::NativeFn("Object.values".into()));
        object_obj.insert("entries".into(), JsVal::NativeFn("Object.entries".into()));
        object_obj.insert("hasOwn".into(), JsVal::NativeFn("Object.hasOwn".into()));

        let mut array_obj = BTreeMap::new();
        array_obj.insert("isArray".into(), JsVal::NativeFn("Array.isArray".into()));

        global.insert("lx".into(), JsVal::Object(lx_obj));
        global.insert("globalThis".into(), JsVal::Object(global_this));
        global.insert("console".into(), JsVal::Object(console_obj));
        global.insert("JSON".into(), JsVal::Object(json_obj));
        global.insert("Promise".into(), JsVal::Object(promise_obj));
        global.insert("Buffer".into(), JsVal::Object(buf_utils));
        global.insert("Math".into(), JsVal::Object(math_obj));
        global.insert("Date".into(), JsVal::Object(date_obj));
        global.insert("Object".into(), JsVal::Object(object_obj));
        global.insert("Array".into(), JsVal::Object(array_obj));
        global.insert(
            "encodeURIComponent".into(),
            JsVal::NativeFn("encodeURIComponent".into()),
        );
        global.insert(
            "decodeURIComponent".into(),
            JsVal::NativeFn("decodeURIComponent".into()),
        );
        global.insert("atob".into(), JsVal::NativeFn("atob".into()));
        global.insert("btoa".into(), JsVal::NativeFn("btoa".into()));
        global.insert("parseInt".into(), JsVal::NativeFn("parseInt".into()));
        global.insert("String".into(), JsVal::NativeFn("String".into()));
        global.insert("Number".into(), JsVal::NativeFn("Number".into()));
        global.insert("Boolean".into(), JsVal::NativeFn("Boolean".into()));
        global.insert("setTimeout".into(), JsVal::NativeFn("setTimeout".into()));
        global.insert("clearTimeout".into(), JsVal::NativeFn("clearTimeout".into()));
        global.insert("setInterval".into(), JsVal::NativeFn("setInterval".into()));
        global.insert("clearInterval".into(), JsVal::NativeFn("clearInterval".into()));
        global.insert(
            "queueMicrotask".into(),
            JsVal::NativeFn("queueMicrotask".into()),
        );
        global.insert("fetch".into(), JsVal::NativeFn("fetch".into()));
        global.insert("URL".into(), JsVal::NativeFn("URL".into()));
        global.insert(
            "URLSearchParams".into(),
            JsVal::NativeFn("URLSearchParams".into()),
        );
        global.insert("TextEncoder".into(), JsVal::NativeFn("TextEncoder".into()));
        global.insert("TextDecoder".into(), JsVal::NativeFn("TextDecoder".into()));

        let max_ms = limits.init_timeout_ms.max(limits.call_timeout_ms);
        Self {
            scopes: vec![global],
            step_count: 0,
            max_steps: 25_000,
            deadline: Instant::now() + Duration::from_millis(max_ms.clamp(100, 15_000)),
            interrupted,
            console: Vec::new(),
            inited_sources: BTreeMap::new(),
            update_alert: None,
            alert_deadline: None,
            max_timers: limits.max_timers.min(64),
            request_handler: None,
            handler_scope:HashMap::new(),
            call_depth: 0,
            microtasks: VecDeque::new(),
            pending_http: VecDeque::new(),
            timers: Vec::new(),
            next_timer_id: 1,
            script_generation: 1,
        }
    }

    /// 清理所有未决定时器与微任务队列并推进脚本代号，确保超时或中断退出时零句柄泄漏。
    pub fn cleanup_event_loop(&mut self) {
        self.microtasks.clear();
        self.pending_http.clear();
        self.timers.clear();
        self.script_generation = self.script_generation.wrapping_add(1);
    }

    /// 按 ECMAScript 顺序驱动微任务队列与受预算保护的定时器事件循环（微任务恒先于下一个 timer）。
    fn drain_event_loop(
        &mut self,
        http_bridge: &mut Option<HostHttpBridge<'_>>,
    ) -> Result<(), JsHostError> {
        self.drain_event_loop_until(None, true, http_bridge)
    }

    /// 收集当前非全局局部作用域的变量快照，供异步定时器与微任务闭包回溯外层绑定（如 `Promise` 的 `resolve`/`reject`）。
    fn snapshot_local_scopes(&self) -> HashMap<String, JsVal> {
        let mut captured = HashMap::new();
        for scope in self.scopes.iter().skip(1) {
            for (k, v) in scope {
                captured.insert(k.clone(), v.clone());
            }
        }
        captured
    }

    /// 在保留活跃作用域的前提下，仅补入已退出外层作用域的捕获变量来执行异步回调。
    fn invoke_captured_callback(
        &mut self,
        cb: &JsVal,
        captured: HashMap<String, JsVal>,
        http_bridge: &mut Option<HostHttpBridge<'_>>,
    ) -> Result<JsVal, JsHostError> {
        self.invoke_captured_args(cb,captured,Vec::new(),http_bridge)
    }

    fn invoke_captured_args(
        &mut self,
        cb:&JsVal,
        captured:HashMap<String,JsVal>,
        args:Vec<JsVal>,
        http_bridge:&mut Option<HostHttpBridge<'_>>,
    )->Result<JsVal,JsHostError>{
        let mut missing = HashMap::new();
        for (k, v) in captured {
            if !self.scopes.iter().any(|s| s.contains_key(&k)) {
                missing.insert(k, v);
            }
        }
        let pushed = !missing.is_empty();
        if pushed {
            self.scopes.push(missing);
        }
        let res = self.invoke_value(cb, args, http_bridge);
        if pushed {
            self.scopes.pop();
        }
        res
    }

    /// 驱动微任务与定时器事件循环，若指定 `(resolve_slot, reject_slot)` 则在任一槽位被写入后立即返回。
    fn drain_event_loop_until(
        &mut self,
        stop_slots: Option<(&str, &str)>,
        initializing: bool,
        http_bridge: &mut Option<HostHttpBridge<'_>>,
    ) -> Result<(), JsHostError> {
        loop {
            self.check_budget()?;
            // 先排空全部微任务队列。
            while let Some((cb, captured)) = self.microtasks.pop_front() {
                self.check_budget()?;
                let _ = self.invoke_captured_callback(&cb, captured, http_bridge)?;
                if let Some((rk, jk)) = stop_slots {
                    if !matches!(self.get_var(rk), JsVal::Undefined)
                        || !matches!(self.get_var(jk), JsVal::Undefined)
                    {
                        return Ok(());
                    }
                }
            }

            self.timers.retain(|t| !t.cancelled);
            // Run callbacks after the calling JS turn. This also lets a synchronous
            // cancel or queued microtask withdraw the request before any I/O.
            if let Some(pending)=self.pending_http.pop_front() {
                let response=if pending.cancelled {Err("request cancelled".to_owned())}
                    else {vm_http_request(&pending.url,&pending.options,http_bridge)};
                self.check_budget()?;
                let args=match response {
                    Ok(resp)=>{
                        let message=reqwest::StatusCode::from_u16(resp.status_code).ok()
                            .and_then(|code|code.canonical_reason()).unwrap_or_default();
                        let mut obj=BTreeMap::new();
                        obj.insert("statusCode".into(),JsVal::Number(resp.status_code as f64));
                        obj.insert("statusMessage".into(),JsVal::Str(message.into()));
                        obj.insert("bytes".into(),JsVal::Number(resp.body_bytes.len() as f64));
                        obj.insert("raw".into(),JsVal::Bytes(resp.body_bytes));
                        obj.insert("headers".into(),JsVal::Object(resp.headers.into_iter()
                            .map(|(k,v)|(k.to_ascii_lowercase(),JsVal::Str(v))).collect()));
                        let body=JsVal::from_json(&resp.body);
                        obj.insert("body".into(),body.clone());
                        vec![JsVal::Null,JsVal::Object(obj),body]
                    },
                    Err(error)=>vec![JsVal::from_json(&json!({"message":error})),JsVal::Null,JsVal::Null],
                };
                self.invoke_captured_args(&pending.callback,pending.captured,args,http_bridge)?;
                if let Some((rk,jk))=stop_slots{
                    if !matches!(self.get_var(rk),JsVal::Undefined) || !matches!(self.get_var(jk),JsVal::Undefined){
                        return Ok(());
                    }
                }
                continue;
            }
            if initializing {
                if !self.inited_sources.is_empty() && self.request_handler.is_some() {
                    return Ok(());
                }
                if let Some(deadline) = self.alert_deadline {
                    if !self.timers.iter().any(|t| t.interval_ms.is_none() && t.due_at <= deadline)
                        || Instant::now() >= deadline {
                        return Ok(());
                    }
                }
            }
            if self.timers.is_empty() {
                return Ok(());
            }

            // 找出最早到期的定时器并可中断等待。
            let next_due = self
                .timers
                .iter()
                .map(|t| t.due_at)
                .min()
                .unwrap_or_else(Instant::now);
            while Instant::now() < next_due {
                self.check_budget()?;
                let remaining = next_due.saturating_duration_since(Instant::now());
                let slice = remaining.min(Duration::from_millis(5));
                if !slice.is_zero() {
                    std::thread::sleep(slice);
                }
            }

            // 按 id 顺序触发一个已到期定时器，随后立即回到循环顶部优先排空其产生的新微任务。
            let now = Instant::now();
            let due_idx = self
                .timers
                .iter()
                .enumerate()
                .filter(|(_, t)| !t.cancelled && t.due_at <= now)
                .min_by_key(|(_, t)| (t.due_at, t.id))
                .map(|(i, _)| i);

            if let Some(idx) = due_idx {
                let cb = self.timers[idx].callback.clone();
                let captured = self.timers[idx].captured.clone();
                if let Some(interval_ms) = self.timers[idx].interval_ms {
                    self.timers[idx].due_at = Instant::now() + Duration::from_millis(interval_ms.max(1));
                } else {
                    self.timers.remove(idx);
                }
                let _ = self.invoke_captured_callback(&cb, captured, http_bridge)?;
                if let Some((rk, jk)) = stop_slots {
                    if !matches!(self.get_var(rk), JsVal::Undefined)
                        || !matches!(self.get_var(jk), JsVal::Undefined)
                    {
                        return Ok(());
                    }
                }
            }
        }
    }

    /// 每次循环迭代与语句执行前检查步数预算、墙钟截止时间和外部中断标志，确保死循环必被硬中止。
    pub fn check_budget(&mut self) -> Result<(), JsHostError> {
        self.step_count += 1;
        if self.step_count > self.max_steps
            || self.interrupted.load(Ordering::Relaxed)
            || Instant::now() > self.deadline
        {
            return Err(JsHostError::Interrupted);
        }
        Ok(())
    }

    /// 在当前作用域链中查找变量值。
    fn get_var(&self, name: &str) -> JsVal {
        for scope in self.scopes.iter().rev() {
            if let Some(v) = scope.get(name) {
                return v.clone();
            }
        }
        JsVal::Undefined
    }

    /// 在当前最内层作用域定义变量。
    fn define_var(&mut self, name: String, val: JsVal) {
        if let Some(top) = self.scopes.last_mut() {
            top.insert(name, val);
        }
    }

    /// 更新最近一层已声明变量；若均未声明则写入当前作用域。
    fn assign_var(&mut self, name: &str, val: JsVal) {
        for scope in self.scopes.iter_mut().rev() {
            if scope.contains_key(name) {
                scope.insert(name.to_owned(), val);
                return;
            }
        }
        self.define_var(name.to_owned(), val);
    }

    /// 执行一段完整 JS 脚本正文（初始化阶段无外网回调或传入受限 HTTP 桥接），退出前排空并清理事件循环。
    pub fn eval_script(
        &mut self,
        script: &str,
        mut http_bridge: Option<HostHttpBridge<'_>>,
    ) -> Result<JsVal, JsHostError> {
        let tokens = tokenize(script)?;
        let mut cursor = 0usize;
        let result = (|| {
            let flow = self.exec_block(&tokens, &mut cursor, false, &mut http_bridge)?;
            match flow {
                VmFlow::Normal(v) | VmFlow::Return(v) => {
                    self.drain_event_loop(&mut http_bridge)?;
                    Ok(v)
                }
                VmFlow::Throw(err) => Err(JsHostError::Runtime(err.to_js_string())),
                VmFlow::Break | VmFlow::Continue => {
                    self.drain_event_loop(&mut http_bridge)?;
                    Ok(JsVal::Undefined)
                }
            }
        })();
        self.cleanup_event_loop();
        result
    }

    /// 调用脚本通过 `lx.on(EVENT_NAMES.request, fn)` 注册的动态请求处理器并返回解析后的 JSON 结果。
    pub fn invoke_registered_request(
        &mut self,
        req: &LxUrlRequest,
        mut http_bridge: Option<HostHttpBridge<'_>>,
    ) -> Result<Value, JsHostError> {
        let Some(handler) = self.request_handler.clone() else {
            return Err(JsHostError::Runtime(
                "script did not register lx.on('request', handler)".into(),
            ));
        };
        let info=if req.action=="musicSearch" {
            req.music_info.clone()
        }else{
            json!({"type":req.quality,"musicInfo":req.music_info})
        };
        let arg_obj = JsVal::from_json(&json!({
            "source": req.platform,
            "action": req.action,
            "info":info
        }));
        let result = (|| {
            let captured=self.handler_scope.clone();
            let val=self.invoke_captured_args(&JsVal::Func(handler),captured,vec![arg_obj],&mut http_bridge)?;
            self.drain_event_loop_until(None, false, &mut http_bridge)?;
            Ok(match val {
                JsVal::Promise {
                    resolved: true,
                    value,
                } => value.to_json(),
                JsVal::Promise {
                    resolved: false,
                    value,
                } => return Err(JsHostError::Runtime(value.to_js_string())),
                other => other.to_json(),
            })
        })();
        self.cleanup_event_loop();
        result
    }

    /// 执行一个语句块直到遇到 `}` 或输入末尾。
    fn exec_block(
        &mut self,
        tokens: &[VmToken],
        cursor: &mut usize,
        stop_on_rbrace: bool,
        http_bridge: &mut Option<HostHttpBridge<'_>>,
    ) -> Result<VmFlow, JsHostError> {
        let mut last = JsVal::Undefined;
        while *cursor < tokens.len() {
            self.check_budget()?;
            match &tokens[*cursor] {
                VmToken::Eof => break,
                VmToken::Punct(p) if p == "}" && stop_on_rbrace => {
                    *cursor += 1;
                    break;
                }
                VmToken::Punct(p) if p == ";" => {
                    *cursor += 1;
                    continue;
                }
                _ => {}
            }
            let flow = self.exec_stmt(tokens, cursor, http_bridge)?;
            match flow {
                VmFlow::Normal(v) => last = v,
                other => return Ok(other),
            }
        }
        Ok(VmFlow::Normal(last))
    }

    /// 执行单条 JavaScript 语句（变量声明、函数声明、控制流、块或表达式语句）。
    fn exec_stmt(
        &mut self,
        tokens: &[VmToken],
        cursor: &mut usize,
        http_bridge: &mut Option<HostHttpBridge<'_>>,
    ) -> Result<VmFlow, JsHostError> {
        self.check_budget()?;
        match tokens.get(*cursor) {
            Some(VmToken::Punct(p)) if p == "{" => {
                *cursor += 1;
                self.scopes.push(HashMap::new());
                let res = self.exec_block(tokens, cursor, true, http_bridge);
                self.scopes.pop();
                res
            }
            Some(VmToken::Ident(kw)) if matches!(kw.as_str(), "const" | "let" | "var") => {
                *cursor += 1;
                self.exec_var_decl(tokens, cursor, http_bridge)
            }
            Some(VmToken::Ident(kw)) if kw == "async" => {
                if matches!(tokens.get(*cursor + 1), Some(VmToken::Ident(f)) if f == "function") {
                    *cursor += 2;
                    self.exec_fn_decl(tokens, cursor, true)
                } else {
                    let v = self.eval_expr(tokens, cursor, http_bridge)?;
                    skip_semi(tokens, cursor);
                    Ok(VmFlow::Normal(v))
                }
            }
            Some(VmToken::Ident(kw)) if kw == "function" => {
                *cursor += 1;
                self.exec_fn_decl(tokens, cursor, false)
            }
            Some(VmToken::Ident(kw)) if kw == "return" => {
                *cursor += 1;
                let v = if matches!(
                    tokens.get(*cursor),
                    Some(VmToken::Punct(p)) if p == ";" || p == "}"
                ) || matches!(tokens.get(*cursor), Some(VmToken::Eof) | None)
                {
                    JsVal::Undefined
                } else {
                    self.eval_expr(tokens, cursor, http_bridge)?
                };
                skip_semi(tokens, cursor);
                Ok(VmFlow::Return(v))
            }
            Some(VmToken::Ident(kw)) if kw == "break" => {
                *cursor += 1;
                skip_semi(tokens, cursor);
                Ok(VmFlow::Break)
            }
            Some(VmToken::Ident(kw)) if kw == "continue" => {
                *cursor += 1;
                skip_semi(tokens, cursor);
                Ok(VmFlow::Continue)
            }
            Some(VmToken::Ident(kw)) if kw == "throw" => {
                *cursor += 1;
                let v = self.eval_expr(tokens, cursor, http_bridge)?;
                skip_semi(tokens, cursor);
                Ok(VmFlow::Throw(v))
            }
            Some(VmToken::Ident(kw)) if kw == "if" => {
                *cursor += 1;
                expect_punct(tokens, cursor, "(")?;
                let cond = self.eval_expr(tokens, cursor, http_bridge)?;
                expect_punct(tokens, cursor, ")")?;
                if cond.is_truthy() {
                    let flow = self.exec_stmt(tokens, cursor, http_bridge)?;
                    if matches!(tokens.get(*cursor), Some(VmToken::Ident(e)) if e == "else") {
                        *cursor += 1;
                        skip_stmt(tokens, cursor);
                    }
                    Ok(flow)
                } else {
                    skip_stmt(tokens, cursor);
                    if matches!(tokens.get(*cursor), Some(VmToken::Ident(e)) if e == "else") {
                        *cursor += 1;
                        self.exec_stmt(tokens, cursor, http_bridge)
                    } else {
                        Ok(VmFlow::Normal(JsVal::Undefined))
                    }
                }
            }
            Some(VmToken::Ident(kw)) if kw == "while" => {
                *cursor += 1;
                expect_punct(tokens, cursor, "(")?;
                let cond_start = *cursor;
                let cond_end = find_matching_delim(tokens, cond_start, "(", ")");
                let body_start = cond_end + 1;
                let mut body_end = body_start;
                skip_stmt(tokens, &mut body_end);

                loop {
                    self.check_budget()?;
                    let mut c = cond_start;
                    let cond = self.eval_expr(tokens, &mut c, http_bridge)?;
                    if !cond.is_truthy() {
                        break;
                    }
                    let mut b = body_start;
                    match self.exec_stmt(tokens, &mut b, http_bridge)? {
                        VmFlow::Normal(_) | VmFlow::Continue => {}
                        VmFlow::Break => break,
                        other => {
                            *cursor = body_end;
                            return Ok(other);
                        }
                    }
                }
                *cursor = body_end;
                Ok(VmFlow::Normal(JsVal::Undefined))
            }
            Some(VmToken::Ident(kw)) if kw == "for" => {
                *cursor += 1;
                expect_punct(tokens, cursor, "(")?;
                let header_end = find_matching_delim(tokens, *cursor, "(", ")");
                self.scopes.push(HashMap::new());
                // init
                if !matches!(tokens.get(*cursor), Some(VmToken::Punct(p)) if p == ";") {
                    let _ = self.exec_stmt(tokens, cursor, http_bridge)?;
                } else {
                    *cursor += 1;
                }
                let cond_start = *cursor;
                while *cursor < header_end
                    && !matches!(tokens.get(*cursor), Some(VmToken::Punct(p)) if p == ";")
                {
                    *cursor += 1;
                }
                let cond_end = *cursor;
                if *cursor < header_end {
                    *cursor += 1;
                }
                let step_start = *cursor;
                let step_end = header_end;
                let body_start = header_end + 1;
                let mut body_end = body_start;
                skip_stmt(tokens, &mut body_end);

                let mut result = Ok(VmFlow::Normal(JsVal::Undefined));
                loop {
                    if let Err(e) = self.check_budget() {
                        result = Err(e);
                        break;
                    }
                    if cond_start < cond_end {
                        let mut c = cond_start;
                        match self.eval_expr(tokens, &mut c, http_bridge) {
                            Ok(v) if v.is_truthy() => {}
                            Ok(_) => break,
                            Err(e) => {
                                result = Err(e);
                                break;
                            }
                        }
                    }
                    let mut b = body_start;
                    match self.exec_stmt(tokens, &mut b, http_bridge) {
                        Ok(VmFlow::Normal(_)) | Ok(VmFlow::Continue) => {}
                        Ok(VmFlow::Break) => break,
                        Ok(other) => {
                            result = Ok(other);
                            break;
                        }
                        Err(e) => {
                            result = Err(e);
                            break;
                        }
                    }
                    if step_start < step_end {
                        let mut s = step_start;
                        if let Err(e) = self.eval_expr(tokens, &mut s, http_bridge) {
                            result = Err(e);
                            break;
                        }
                    }
                }
                self.scopes.pop();
                *cursor = body_end;
                result
            }
            Some(VmToken::Ident(kw)) if kw == "try" => {
                *cursor += 1;
                let try_res = self.exec_stmt(tokens, cursor, http_bridge);
                if matches!(tokens.get(*cursor), Some(VmToken::Ident(c)) if c == "catch") {
                    *cursor += 1;
                    let mut err_var = None;
                    if matches!(tokens.get(*cursor), Some(VmToken::Punct(p)) if p == "(") {
                        *cursor += 1;
                        if let Some(VmToken::Ident(name)) = tokens.get(*cursor) {
                            err_var = Some(name.clone());
                            *cursor += 1;
                        }
                        let _ = expect_punct(tokens, cursor, ")");
                    }
                    match try_res {
                        Ok(VmFlow::Throw(err_val)) => {
                            self.scopes.push(HashMap::new());
                            if let Some(name) = err_var {
                                self.define_var(name, err_val);
                            }
                            let catch_res = self.exec_stmt(tokens, cursor, http_bridge);
                            self.scopes.pop();
                            catch_res
                        }
                        Err(JsHostError::Runtime(msg)) => {
                            self.scopes.push(HashMap::new());
                            if let Some(name) = err_var {
                                let mut obj = BTreeMap::new();
                                obj.insert("message".into(), JsVal::Str(msg));
                                self.define_var(name, JsVal::Object(obj));
                            }
                            let catch_res = self.exec_stmt(tokens, cursor, http_bridge);
                            self.scopes.pop();
                            catch_res
                        }
                        other => {
                            skip_stmt(tokens, cursor);
                            other
                        }
                    }
                } else {
                    try_res
                }
            }
            _ => {
                let v = self.eval_expr(tokens, cursor, http_bridge)?;
                skip_semi(tokens, cursor);
                Ok(VmFlow::Normal(v))
            }
        }
    }

    /// 执行变量声明（支持普通标识符与 `{ a, b: alias }` 对象解构）。
    fn exec_var_decl(
        &mut self,
        tokens: &[VmToken],
        cursor: &mut usize,
        http_bridge: &mut Option<HostHttpBridge<'_>>,
    ) -> Result<VmFlow, JsHostError> {
        loop {
            if matches!(tokens.get(*cursor), Some(VmToken::Punct(p)) if p == "{") {
                *cursor += 1;
                let mut bindings: Vec<(String, String)> = Vec::new();
                while let Some(tok) = tokens.get(*cursor) {
                    if matches!(tok, VmToken::Punct(p) if p == "}") {
                        *cursor += 1;
                        break;
                    }
                    if let VmToken::Ident(key) = tok {
                        let key_name = key.clone();
                        *cursor += 1;
                        let local = if matches!(tokens.get(*cursor), Some(VmToken::Punct(p)) if p == ":")
                        {
                            *cursor += 1;
                            if let Some(VmToken::Ident(alias)) = tokens.get(*cursor) {
                                *cursor += 1;
                                alias.clone()
                            } else {
                                key_name.clone()
                            }
                        } else {
                            key_name.clone()
                        };
                        bindings.push((key_name, local));
                    } else {
                        *cursor += 1;
                    }
                }
                expect_punct(tokens, cursor, "=")?;
                let rhs = self.eval_expr(tokens, cursor, http_bridge)?;
                for (prop, local) in bindings {
                    let val = get_property(&rhs, &prop);
                    self.define_var(local, val);
                }
            } else if let Some(VmToken::Ident(name)) = tokens.get(*cursor).cloned() {
                *cursor += 1;
                let val = if matches!(tokens.get(*cursor), Some(VmToken::Punct(p)) if p == "=") {
                    *cursor += 1;
                    self.eval_expr(tokens, cursor, http_bridge)?
                } else {
                    JsVal::Undefined
                };
                self.define_var(name, val);
            } else {
                break;
            }
            if matches!(tokens.get(*cursor), Some(VmToken::Punct(p)) if p == ",") {
                *cursor += 1;
            } else {
                break;
            }
        }
        skip_semi(tokens, cursor);
        Ok(VmFlow::Normal(JsVal::Undefined))
    }

    /// 解析并注册具名函数声明。
    fn exec_fn_decl(
        &mut self,
        tokens: &[VmToken],
        cursor: &mut usize,
        is_async: bool,
    ) -> Result<VmFlow, JsHostError> {
        let name = match tokens.get(*cursor) {
            Some(VmToken::Ident(n)) => {
                *cursor += 1;
                n.clone()
            }
            _ => return Err(JsHostError::Runtime("expected function name".into())),
        };
        let func = parse_fn_after_name(tokens, cursor, is_async)?;
        self.define_var(name, JsVal::Func(func));
        Ok(VmFlow::Normal(JsVal::Undefined))
    }

    /// 求值完整表达式（赋值、三元、逻辑、比较、加减乘除、成员调用）。
    fn eval_expr(
        &mut self,
        tokens: &[VmToken],
        cursor: &mut usize,
        http_bridge: &mut Option<HostHttpBridge<'_>>,
    ) -> Result<JsVal, JsHostError> {
        self.check_budget()?;
        // 检查简单赋值 `ident = expr` / `ident += expr`。
        if let Some(VmToken::Ident(name)) = tokens.get(*cursor).cloned() {
            if let Some(VmToken::Punct(op)) = tokens.get(*cursor + 1).cloned() {
                if matches!(op.as_str(), "=" | "+=" | "-=") {
                    *cursor += 2;
                    let rhs = self.eval_expr(tokens, cursor, http_bridge)?;
                    let next = match op.as_str() {
                        "=" => rhs,
                        "+=" => js_add(self.get_var(&name), rhs),
                        "-=" => JsVal::Number(self.get_var(&name).to_number() - rhs.to_number()),
                        _ => unreachable!(),
                    };
                    self.assign_var(&name, next.clone());
                    return Ok(next);
                }
            }
        }
        self.eval_ternary(tokens, cursor, http_bridge)
    }

    /// 求值三元条件表达式 `cond ? a : b`。
    fn eval_ternary(
        &mut self,
        tokens: &[VmToken],
        cursor: &mut usize,
        http_bridge: &mut Option<HostHttpBridge<'_>>,
    ) -> Result<JsVal, JsHostError> {
        let cond = self.eval_nullish_or(tokens, cursor, http_bridge)?;
        if matches!(tokens.get(*cursor), Some(VmToken::Punct(p)) if p == "?") {
            *cursor += 1;
            let then_v = self.eval_expr(tokens, cursor, http_bridge)?;
            expect_punct(tokens, cursor, ":")?;
            let else_v = self.eval_expr(tokens, cursor, http_bridge)?;
            return Ok(if cond.is_truthy() { then_v } else { else_v });
        }
        Ok(cond)
    }

    /// 求值逻辑或 `||` 与空值合并 `??`。
    fn eval_nullish_or(
        &mut self,
        tokens: &[VmToken],
        cursor: &mut usize,
        http_bridge: &mut Option<HostHttpBridge<'_>>,
    ) -> Result<JsVal, JsHostError> {
        let mut left = self.eval_and(tokens, cursor, http_bridge)?;
        while let Some(VmToken::Punct(op)) = tokens.get(*cursor).cloned() {
            if op == "||" {
                *cursor += 1;
                let right = self.eval_and(tokens, cursor, http_bridge)?;
                if !left.is_truthy() {
                    left = right;
                }
            } else if op == "??" {
                *cursor += 1;
                let right = self.eval_and(tokens, cursor, http_bridge)?;
                if matches!(left, JsVal::Null | JsVal::Undefined) {
                    left = right;
                }
            } else {
                break;
            }
        }
        Ok(left)
    }

    /// 求值逻辑与 `&&`。
    fn eval_and(
        &mut self,
        tokens: &[VmToken],
        cursor: &mut usize,
        http_bridge: &mut Option<HostHttpBridge<'_>>,
    ) -> Result<JsVal, JsHostError> {
        let mut left = self.eval_equality(tokens, cursor, http_bridge)?;
        while matches!(tokens.get(*cursor), Some(VmToken::Punct(op)) if op == "&&") {
            *cursor += 1;
            let right = self.eval_equality(tokens, cursor, http_bridge)?;
            if left.is_truthy() {
                left = right;
            }
        }
        Ok(left)
    }

    /// 求值相等性与关系比较运算符。
    fn eval_equality(
        &mut self,
        tokens: &[VmToken],
        cursor: &mut usize,
        http_bridge: &mut Option<HostHttpBridge<'_>>,
    ) -> Result<JsVal, JsHostError> {
        let mut left = self.eval_additive(tokens, cursor, http_bridge)?;
        while let Some(VmToken::Punct(op)) = tokens.get(*cursor).cloned() {
            if !matches!(
                op.as_str(),
                "===" | "!==" | "==" | "!=" | "<" | "<=" | ">" | ">="
            ) {
                break;
            }
            *cursor += 1;
            let right = self.eval_additive(tokens, cursor, http_bridge)?;
            let res = match op.as_str() {
                "===" | "==" => js_eq(&left, &right),
                "!==" | "!=" => !js_eq(&left, &right),
                "<" => left.to_number() < right.to_number(),
                "<=" => left.to_number() <= right.to_number(),
                ">" => left.to_number() > right.to_number(),
                ">=" => left.to_number() >= right.to_number(),
                _ => false,
            };
            left = JsVal::Bool(res);
        }
        Ok(left)
    }

    /// 求值加减表达式（支持字符串拼接与数值运算）。
    fn eval_additive(
        &mut self,
        tokens: &[VmToken],
        cursor: &mut usize,
        http_bridge: &mut Option<HostHttpBridge<'_>>,
    ) -> Result<JsVal, JsHostError> {
        let mut left = self.eval_mul(tokens, cursor, http_bridge)?;
        while let Some(VmToken::Punct(op)) = tokens.get(*cursor).cloned() {
            if op != "+" && op != "-" {
                break;
            }
            *cursor += 1;
            let right = self.eval_mul(tokens, cursor, http_bridge)?;
            left = if op == "+" {
                js_add(left, right)
            } else {
                JsVal::Number(left.to_number() - right.to_number())
            };
        }
        Ok(left)
    }

    /// 求值乘除与取模表达式。
    fn eval_mul(
        &mut self,
        tokens: &[VmToken],
        cursor: &mut usize,
        http_bridge: &mut Option<HostHttpBridge<'_>>,
    ) -> Result<JsVal, JsHostError> {
        let mut left = self.eval_unary(tokens, cursor, http_bridge)?;
        while let Some(VmToken::Punct(op)) = tokens.get(*cursor).cloned() {
            if !matches!(op.as_str(), "*" | "/" | "%") {
                break;
            }
            *cursor += 1;
            let right = self.eval_unary(tokens, cursor, http_bridge)?;
            let l = left.to_number();
            let r = right.to_number();
            left = JsVal::Number(match op.as_str() {
                "*" => l * r,
                "/" => l / r,
                "%" => l % r,
                _ => f64::NAN,
            });
        }
        Ok(left)
    }

    /// 求值一元前缀运算符（`!`, `-`, `typeof`, `await`, `new`）。
    fn eval_unary(
        &mut self,
        tokens: &[VmToken],
        cursor: &mut usize,
        http_bridge: &mut Option<HostHttpBridge<'_>>,
    ) -> Result<JsVal, JsHostError> {
        match tokens.get(*cursor).cloned() {
            Some(VmToken::Punct(op)) if op == "!" => {
                *cursor += 1;
                let v = self.eval_unary(tokens, cursor, http_bridge)?;
                Ok(JsVal::Bool(!v.is_truthy()))
            }
            Some(VmToken::Punct(op)) if op == "-" => {
                *cursor += 1;
                let v = self.eval_unary(tokens, cursor, http_bridge)?;
                Ok(JsVal::Number(-v.to_number()))
            }
            Some(VmToken::Ident(kw)) if kw == "typeof" => {
                *cursor += 1;
                let v = self.eval_unary(tokens, cursor, http_bridge)?;
                let kind = match v {
                    JsVal::Undefined => "undefined",
                    JsVal::Bool(_) => "boolean",
                    JsVal::Number(_) => "number",
                    JsVal::Str(_) => "string",
                    JsVal::Func(_) | JsVal::NativeFn(_) => "function",
                    _ => "object",
                };
                Ok(JsVal::Str(kind.into()))
            }
            Some(VmToken::Ident(kw)) if kw == "await" => {
                *cursor += 1;
                let v = self.eval_unary(tokens, cursor, http_bridge)?;
                match v {
                    JsVal::Promise {
                        resolved: true,
                        value,
                    } => Ok(*value),
                    JsVal::Promise {
                        resolved: false,
                        value,
                    } => Err(JsHostError::Runtime(value.to_js_string())),
                    other => Ok(other),
                }
            }
            Some(VmToken::Ident(kw)) if kw == "new" => {
                *cursor += 1;
                self.eval_new_expr(tokens, cursor, http_bridge)
            }
            _ => self.eval_postfix(tokens, cursor, http_bridge),
        }
    }

    /// 处理 `new Promise(executor)`、`new URL(s)` 与 `new Error(msg)` 构造表达式。
    fn eval_new_expr(
        &mut self,
        tokens: &[VmToken],
        cursor: &mut usize,
        http_bridge: &mut Option<HostHttpBridge<'_>>,
    ) -> Result<JsVal, JsHostError> {
        let ctor = match tokens.get(*cursor).cloned() {
            Some(VmToken::Ident(n)) => {
                *cursor += 1;
                n
            }
            _ => return self.eval_postfix(tokens, cursor, http_bridge),
        };
        let args = if matches!(tokens.get(*cursor), Some(VmToken::Punct(p)) if p == "(") {
            self.eval_call_args(tokens, cursor, http_bridge)?
        } else {
            Vec::new()
        };
        match ctor.as_str() {
            "Promise" => {
                if let Some(JsVal::Func(executor)) = args.into_iter().next() {
                    // 使用内建一次性回调执行 Promise 构造体，若构造体通过微任务或定时器异步 resolve，则受预算驱动直到落定。
                    let r_key = format!("__p_res_{}", self.step_count);
                    let j_key = format!("__p_rej_{}", self.step_count);
                    self.scopes.push(HashMap::new());
                    let res_fn = JsVal::NativeFn(format!("promise.resolve_slot:{r_key}"));
                    let rej_fn = JsVal::NativeFn(format!("promise.reject_slot:{j_key}"));
                    self.define_var(r_key.clone(), JsVal::Undefined);
                    self.define_var(j_key.clone(), JsVal::Undefined);
                    let exec_res = self.call_js_function(&executor, vec![res_fn, rej_fn], http_bridge);
                    if let Err(err) = exec_res {
                        self.scopes.pop();
                        return Err(err);
                    }
                    if matches!(self.get_var(&r_key), JsVal::Undefined)
                        && matches!(self.get_var(&j_key), JsVal::Undefined)
                        && (!self.microtasks.is_empty() || !self.timers.is_empty() || !self.pending_http.is_empty())
                    {
                        if let Err(err) = self.drain_event_loop_until(Some((&r_key, &j_key)), false, http_bridge) {
                            self.scopes.pop();
                            return Err(err);
                        }
                    }
                    let res_v = self.get_var(&r_key);
                    let rej_v = self.get_var(&j_key);
                    self.scopes.pop();
                    if let JsVal::Array(mut values)=rej_v {
                        Ok(JsVal::Promise {resolved:false,value:Box::new(values.pop().unwrap_or(JsVal::Undefined))})
                    }else if let JsVal::Array(mut values)=res_v {
                        Ok(flatten_promise(values.pop().unwrap_or(JsVal::Undefined)))
                    }else{
                        Err(JsHostError::Runtime("promise did not settle".into()))
                    }
                } else {
                    Ok(JsVal::Promise {
                        resolved: true,
                        value: Box::new(JsVal::Undefined),
                    })
                }
            }
            "URL" => {
                let raw = args.first().map(JsVal::to_js_string).unwrap_or_default();
                let parsed = if let Some(base_val) = args.get(1) {
                    let base = url::Url::parse(&base_val.to_js_string())
                        .map_err(|e| JsHostError::Runtime(format!("Invalid base URL: {e}")))?;
                    base.join(&raw)
                        .map_err(|e| JsHostError::Runtime(format!("Invalid URL: {e}")))?
                } else {
                    url::Url::parse(&raw)
                        .map_err(|e| JsHostError::Runtime(format!("Invalid URL: {e}")))?
                };
                let search_params = self.create_url_search_params(
                    parsed.query().map(|q| JsVal::Str(q.to_owned())).as_ref(),
                );
                let mut obj = BTreeMap::new();
                obj.insert("href".into(), JsVal::Str(parsed.as_str().to_owned()));
                obj.insert(
                    "origin".into(),
                    JsVal::Str(parsed.origin().ascii_serialization()),
                );
                obj.insert(
                    "protocol".into(),
                    JsVal::Str(format!("{}:", parsed.scheme())),
                );
                obj.insert(
                    "hostname".into(),
                    JsVal::Str(parsed.host_str().unwrap_or_default().to_owned()),
                );
                obj.insert(
                    "port".into(),
                    JsVal::Str(parsed.port().map(|p| p.to_string()).unwrap_or_default()),
                );
                obj.insert("pathname".into(), JsVal::Str(parsed.path().to_owned()));
                obj.insert(
                    "search".into(),
                    JsVal::Str(
                        parsed
                            .query()
                            .map(|q| format!("?{q}"))
                            .unwrap_or_default(),
                    ),
                );
                obj.insert(
                    "hash".into(),
                    JsVal::Str(
                        parsed
                            .fragment()
                            .map(|f| format!("#{f}"))
                            .unwrap_or_default(),
                    ),
                );
                obj.insert("searchParams".into(), search_params);
                Ok(JsVal::Object(obj))
            }
            "URLSearchParams" => Ok(self.create_url_search_params(args.first())),
            "Error" => {
                let msg = args.first().map(JsVal::to_js_string).unwrap_or_default();
                let mut obj = BTreeMap::new();
                obj.insert("message".into(), JsVal::Str(msg));
                Ok(JsVal::Object(obj))
            }
            _ => Ok(JsVal::Object(BTreeMap::new())),
        }
    }

    /// 求值成员访问、下标访问、后缀自增与函数/方法调用链。
    fn eval_postfix(
        &mut self,
        tokens: &[VmToken],
        cursor: &mut usize,
        http_bridge: &mut Option<HostHttpBridge<'_>>,
    ) -> Result<JsVal, JsHostError> {
        // 支持单变量后缀 `i++` / `i--`。
        if let Some(VmToken::Ident(name)) = tokens.get(*cursor).cloned() {
            if let Some(VmToken::Punct(op)) = tokens.get(*cursor + 1).cloned() {
                if op == "++" || op == "--" {
                    *cursor += 2;
                    let cur = self.get_var(&name).to_number();
                    let next = if op == "++" { cur + 1.0 } else { cur - 1.0 };
                    self.assign_var(&name, JsVal::Number(next));
                    return Ok(JsVal::Number(cur));
                }
            }
        }

        let mut ident_root = match tokens.get(*cursor) {
            Some(VmToken::Ident(name))
                if !matches!(
                    name.as_str(),
                    "true" | "false" | "null" | "undefined" | "function" | "async"
                ) =>
            {
                Some(name.clone())
            }
            _ => None,
        };
        let mut current = self.eval_primary(tokens, cursor, http_bridge)?;
        loop {
            self.check_budget()?;
            match tokens.get(*cursor).cloned() {
                Some(VmToken::Punct(p)) if p == "." || p == "?." => {
                    *cursor += 1;
                    let prop = match tokens.get(*cursor).cloned() {
                        Some(VmToken::Ident(k)) => {
                            *cursor += 1;
                            k
                        }
                        _ => break,
                    };
                    if p == "?." && matches!(current, JsVal::Null | JsVal::Undefined) {
                        current = JsVal::Undefined;
                        ident_root = None;
                        continue;
                    }
                    // 检查方法调用 `receiver.prop(args...)`。
                    if matches!(tokens.get(*cursor), Some(VmToken::Punct(lp)) if lp == "(") {
                        let args = self.eval_call_args(tokens, cursor, http_bridge)?;
                        if prop == "push" {
                            if let (Some(var_name), JsVal::Array(mut arr)) =
                                (ident_root.as_deref(), current.clone())
                            {
                                arr.extend(args);
                                let new_len = arr.len() as f64;
                                self.assign_var(var_name, JsVal::Array(arr));
                                current = JsVal::Number(new_len);
                                ident_root = None;
                                continue;
                            }
                        }
                        current = self.call_method(&current, &prop, args, http_bridge)?;
                        ident_root = None;
                    } else {
                        current = get_property(&current, &prop);
                        ident_root = None;
                    }
                }
                Some(VmToken::Punct(p)) if p == "[" => {
                    *cursor += 1;
                    let key_val = self.eval_expr(tokens, cursor, http_bridge)?;
                    expect_punct(tokens, cursor, "]")?;
                    current = get_property(&current, &key_val.to_js_string());
                    ident_root = None;
                }
                Some(VmToken::Punct(p)) if p == "(" => {
                    let args = self.eval_call_args(tokens, cursor, http_bridge)?;
                    current = self.invoke_value(&current, args, http_bridge)?;
                    ident_root = None;
                }
                _ => break,
            }
        }
        Ok(current)
    }

    /// 求值主表达式（字面量、模板串、数组、对象、匿名函数、箭头函数、分组表达式）。
    fn eval_primary(
        &mut self,
        tokens: &[VmToken],
        cursor: &mut usize,
        http_bridge: &mut Option<HostHttpBridge<'_>>,
    ) -> Result<JsVal, JsHostError> {
        // 先检查箭头函数 `async? (a, b) => ...` 或 `async? a => ...`。
        if let Some(arrow) = try_parse_arrow_fn(tokens, cursor) {
            return Ok(JsVal::Func(arrow));
        }

        match tokens.get(*cursor).cloned() {
            Some(VmToken::Number(n)) => {
                *cursor += 1;
                Ok(JsVal::Number(n))
            }
            Some(VmToken::Str(s)) => {
                *cursor += 1;
                Ok(JsVal::Str(s))
            }
            Some(VmToken::Template(raw)) => {
                *cursor += 1;
                let rendered = self.eval_template_str(&raw, http_bridge)?;
                Ok(JsVal::Str(rendered))
            }
            Some(VmToken::Ident(kw)) if kw == "true" => {
                *cursor += 1;
                Ok(JsVal::Bool(true))
            }
            Some(VmToken::Ident(kw)) if kw == "false" => {
                *cursor += 1;
                Ok(JsVal::Bool(false))
            }
            Some(VmToken::Ident(kw)) if kw == "null" => {
                *cursor += 1;
                Ok(JsVal::Null)
            }
            Some(VmToken::Ident(kw)) if kw == "undefined" => {
                *cursor += 1;
                Ok(JsVal::Undefined)
            }
            Some(VmToken::Ident(kw)) if kw == "async" => {
                if matches!(tokens.get(*cursor + 1), Some(VmToken::Ident(f)) if f == "function") {
                    *cursor += 2;
                    if matches!(tokens.get(*cursor), Some(VmToken::Ident(_))) {
                        *cursor += 1;
                    }
                    let func = parse_fn_after_name(tokens, cursor, true)?;
                    Ok(JsVal::Func(func))
                } else {
                    *cursor += 1;
                    Ok(JsVal::Undefined)
                }
            }
            Some(VmToken::Ident(kw)) if kw == "function" => {
                *cursor += 1;
                if matches!(tokens.get(*cursor), Some(VmToken::Ident(_))) {
                    *cursor += 1;
                }
                let func = parse_fn_after_name(tokens, cursor, false)?;
                Ok(JsVal::Func(func))
            }
            Some(VmToken::Ident(name)) => {
                *cursor += 1;
                Ok(self.get_var(&name))
            }
            Some(VmToken::Punct(p)) if p == "(" => {
                *cursor += 1;
                let v = self.eval_expr(tokens, cursor, http_bridge)?;
                expect_punct(tokens, cursor, ")")?;
                Ok(v)
            }
            Some(VmToken::Punct(p)) if p == "[" => {
                *cursor += 1;
                let mut arr = Vec::new();
                while !matches!(tokens.get(*cursor), Some(VmToken::Punct(c)) if c == "]")
                    && *cursor < tokens.len()
                {
                    let v = self.eval_expr(tokens, cursor, http_bridge)?;
                    arr.push(v);
                    if matches!(tokens.get(*cursor), Some(VmToken::Punct(c)) if c == ",") {
                        *cursor += 1;
                    } else {
                        break;
                    }
                }
                expect_punct(tokens, cursor, "]")?;
                Ok(JsVal::Array(arr))
            }
            Some(VmToken::Punct(p)) if p == "{" => {
                *cursor += 1;
                let mut map = BTreeMap::new();
                while !matches!(tokens.get(*cursor), Some(VmToken::Punct(c)) if c == "}")
                    && *cursor < tokens.len()
                {
                    let key = match tokens.get(*cursor).cloned() {
                        Some(VmToken::Ident(k)) | Some(VmToken::Str(k)) => {
                            *cursor += 1;
                            k
                        }
                        Some(VmToken::Number(n)) => {
                            *cursor += 1;
                            JsVal::Number(n).to_js_string()
                        }
                        _ => break,
                    };
                    let val = if matches!(tokens.get(*cursor), Some(VmToken::Punct(c)) if c == ":")
                    {
                        *cursor += 1;
                        self.eval_expr(tokens, cursor, http_bridge)?
                    } else {
                        self.get_var(&key)
                    };
                    map.insert(key, val);
                    if matches!(tokens.get(*cursor), Some(VmToken::Punct(c)) if c == ",") {
                        *cursor += 1;
                    } else {
                        break;
                    }
                }
                expect_punct(tokens, cursor, "}")?;
                Ok(JsVal::Object(map))
            }
            _ => {
                *cursor += 1;
                Ok(JsVal::Undefined)
            }
        }
    }

    /// 求值模板字符串中的 `${expr}` 内插表达式。
    fn eval_template_str(
        &mut self,
        raw: &str,
        http_bridge: &mut Option<HostHttpBridge<'_>>,
    ) -> Result<String, JsHostError> {
        let mut out = String::with_capacity(raw.len());
        let bytes = raw.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'$' && i + 1 < bytes.len() && bytes[i + 1] == b'{' {
                i += 2;
                let start = i;
                let mut depth = 1usize;
                while i < bytes.len() && depth > 0 {
                    if bytes[i] == b'{' {
                        depth += 1;
                    } else if bytes[i] == b'}' {
                        depth -= 1;
                    }
                    if depth > 0 {
                        i += 1;
                    }
                }
                let expr_src = &raw[start..i];
                if i < bytes.len() && bytes[i] == b'}' {
                    i += 1;
                }
                let expr_tokens = tokenize(expr_src)?;
                let mut c = 0;
                let v = self.eval_expr(&expr_tokens, &mut c, http_bridge)?;
                out.push_str(&v.to_js_string());
            } else {
                let ch = raw[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
            }
        }
        Ok(out)
    }

    /// 解析并求值函数调用参数列表 `(a, b, ...)`。
    fn eval_call_args(
        &mut self,
        tokens: &[VmToken],
        cursor: &mut usize,
        http_bridge: &mut Option<HostHttpBridge<'_>>,
    ) -> Result<Vec<JsVal>, JsHostError> {
        expect_punct(tokens, cursor, "(")?;
        let mut args = Vec::new();
        while !matches!(tokens.get(*cursor), Some(VmToken::Punct(p)) if p == ")")
            && *cursor < tokens.len()
        {
            args.push(self.eval_expr(tokens, cursor, http_bridge)?);
            if matches!(tokens.get(*cursor), Some(VmToken::Punct(p)) if p == ",") {
                *cursor += 1;
            } else {
                break;
            }
        }
        expect_punct(tokens, cursor, ")")?;
        Ok(args)
    }

    /// 调用对象上的方法（优先解析内建 `String`/`Array`/`Buffer`/`Promise` 原型方法，其次解析属性函数）。
    fn call_method(
        &mut self,
        receiver: &JsVal,
        prop: &str,
        args: Vec<JsVal>,
        http_bridge: &mut Option<HostHttpBridge<'_>>,
    ) -> Result<JsVal, JsHostError> {
        match receiver {
            JsVal::Str(s) => return Ok(call_string_method(s, prop, &args)),
            JsVal::Array(arr) => return Ok(call_array_method(arr, prop, &args)),
            JsVal::Bytes(b) => {
                if prop == "toString" {
                    let enc = args
                        .first()
                        .map(JsVal::to_js_string)
                        .unwrap_or_else(|| "utf8".into());
                    let text = buffer_to_string(b, &enc).map_err(JsHostError::Runtime)?;
                    return Ok(JsVal::Str(text));
                }
                if prop == "slice" {
                    let start = args.first().map(JsVal::to_number).unwrap_or(0.0).max(0.0) as usize;
                    let end = args.get(1).map(JsVal::to_number).map(|n| n.max(0.0) as usize);
                    let start = start.min(b.len());
                    let end = end.unwrap_or(b.len()).min(b.len()).max(start);
                    return Ok(JsVal::Bytes(b[start..end].to_vec()));
                }
            }
            JsVal::Promise { resolved, value } => {
                if prop == "then" {
                    // `then` 返回新 Promise：回调的返回值若本身是 Promise 则按
                    // 规范展开，避免 `Promise.resolve(x).then(() => other)` 退化为嵌套 Promise。
                    if *resolved {
                        if let Some(cb) = args.first() {
                            let next = self.invoke_value(cb, vec![*value.clone()], http_bridge)?;
                            return Ok(flatten_promise(next));
                        }
                    } else if let Some(cb) = args.get(1) {
                        let next = self.invoke_value(cb, vec![*value.clone()], http_bridge)?;
                        return Ok(flatten_promise(next));
                    }
                    return Ok(receiver.clone());
                }
                if prop == "catch" {
                    if !*resolved {
                        if let Some(cb) = args.first() {
                            let next = self.invoke_value(cb, vec![*value.clone()], http_bridge)?;
                            return Ok(flatten_promise(next));
                        }
                    }
                    return Ok(receiver.clone());
                }
            }
            JsVal::Object(map) => {
                if matches!(map.get("__kind"), Some(JsVal::Str(k)) if k == "Response") {
                    return Ok(match prop {
                        "text" => JsVal::Promise {
                            resolved: true,
                            value: Box::new(
                                map.get("__body_text")
                                    .cloned()
                                    .unwrap_or_else(|| JsVal::Str(String::new())),
                            ),
                        },
                        "json" => JsVal::Promise {
                            resolved: true,
                            value: Box::new(map.get("__body_json").cloned().unwrap_or(JsVal::Null)),
                        },
                        "arrayBuffer" => {
                            let bytes = map
                                .get("__body_bytes")
                                .and_then(|value| match value {
                                    JsVal::Bytes(bytes) => Some(bytes.clone()),
                                    _ => None,
                                })
                                .unwrap_or_else(|| {
                                    map.get("__body_text")
                                        .map(JsVal::to_js_string)
                                        .unwrap_or_default()
                                        .into_bytes()
                                });
                            JsVal::Promise {
                                resolved: true,
                                value: Box::new(JsVal::Bytes(bytes)),
                            }
                        }
                        _ => JsVal::Undefined,
                    });
                }
                if matches!(map.get("__kind"), Some(JsVal::Str(k)) if k == "URLSearchParams") {
                    if let Some(JsVal::Str(slot)) = map.get("__slot") {
                        return self.call_url_search_params_method(slot, prop, &args, http_bridge);
                    }
                }
            }
            _ => {}
        }
        let target = get_property(receiver, prop);
        self.invoke_value(&target, args, http_bridge)
    }

    /// 创建可变 `URLSearchParams` 对象并在全局作用域中登记对应条目存储槽。
    fn create_url_search_params(&mut self, init: Option<&JsVal>) -> JsVal {
        let mut entries: Vec<JsVal> = Vec::new();
        match init {
            Some(JsVal::Str(raw)) => {
                let trimmed = raw.strip_prefix('?').unwrap_or(raw);
                for pair in trimmed.split('&').filter(|p| !p.is_empty()) {
                    let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
                    entries.push(JsVal::Array(vec![
                        JsVal::Str(percent_decode_component(&k.replace('+', " "))),
                        JsVal::Str(percent_decode_component(&v.replace('+', " "))),
                    ]));
                }
            }
            Some(JsVal::Object(map)) => {
                for (k, v) in map {
                    if !k.starts_with("__") {
                        entries.push(JsVal::Array(vec![
                            JsVal::Str(k.clone()),
                            JsVal::Str(v.to_js_string()),
                        ]));
                    }
                }
            }
            _ => {}
        }
        let slot = format!("__usp_{}_{}", self.script_generation, self.next_timer_id);
        self.next_timer_id += 1;
        if let Some(global) = self.scopes.first_mut() {
            global.insert(slot.clone(), JsVal::Array(entries));
        }
        let mut obj = BTreeMap::new();
        obj.insert("__kind".into(), JsVal::Str("URLSearchParams".into()));
        obj.insert("__slot".into(), JsVal::Str(slot));
        JsVal::Object(obj)
    }

    /// 执行 `URLSearchParams` 的 `get`/`set`/`append`/`delete`/`has`/`toString` 方法。
    fn call_url_search_params_method(
        &mut self,
        slot: &str,
        prop: &str,
        args: &[JsVal],
        http_bridge: &mut Option<HostHttpBridge<'_>>,
    ) -> Result<JsVal, JsHostError> {
        let mut entries = match self.scopes.first().and_then(|g| g.get(slot)) {
            Some(JsVal::Array(arr)) => arr.clone(),
            _ => Vec::new(),
        };
        let result = match prop {
            "get" => {
                let target = args.first().map(JsVal::to_js_string).unwrap_or_default();
                entries
                    .iter()
                    .find_map(|item| match item {
                        JsVal::Array(pair) if pair.len() >= 2 && pair[0].to_js_string() == target => {
                            Some(pair[1].clone())
                        }
                        _ => None,
                    })
                    .unwrap_or(JsVal::Null)
            }
            "has" => {
                let target = args.first().map(JsVal::to_js_string).unwrap_or_default();
                let found = entries.iter().any(|item| match item {
                    JsVal::Array(pair) if !pair.is_empty() => pair[0].to_js_string() == target,
                    _ => false,
                });
                JsVal::Bool(found)
            }
            "set" => {
                let key = args.first().map(JsVal::to_js_string).unwrap_or_default();
                let val = args.get(1).map(JsVal::to_js_string).unwrap_or_default();
                let mut replaced = false;
                let mut updated = Vec::with_capacity(entries.len() + 1);
                for item in entries.drain(..) {
                    if let JsVal::Array(pair) = &item {
                        if !pair.is_empty() && pair[0].to_js_string() == key {
                            if !replaced {
                                updated.push(JsVal::Array(vec![
                                    JsVal::Str(key.clone()),
                                    JsVal::Str(val.clone()),
                                ]));
                                replaced = true;
                            }
                            continue;
                        }
                    }
                    updated.push(item);
                }
                if !replaced {
                    updated.push(JsVal::Array(vec![JsVal::Str(key), JsVal::Str(val)]));
                }
                entries = updated;
                JsVal::Undefined
            }
            "append" => {
                let key = args.first().map(JsVal::to_js_string).unwrap_or_default();
                let val = args.get(1).map(JsVal::to_js_string).unwrap_or_default();
                entries.push(JsVal::Array(vec![JsVal::Str(key), JsVal::Str(val)]));
                JsVal::Undefined
            }
            "getAll" => {
                let target = args.first().map(JsVal::to_js_string).unwrap_or_default();
                JsVal::Array(
                    entries
                        .iter()
                        .filter_map(|item| match item {
                            JsVal::Array(pair)
                                if pair.len() >= 2 && pair[0].to_js_string() == target =>
                            {
                                Some(pair[1].clone())
                            }
                            _ => None,
                        })
                        .collect(),
                )
            }
            "keys" => JsVal::Array(
                entries
                    .iter()
                    .filter_map(|item| match item {
                        JsVal::Array(pair) if !pair.is_empty() => Some(pair[0].clone()),
                        _ => None,
                    })
                    .collect(),
            ),
            "values" => JsVal::Array(
                entries
                    .iter()
                    .filter_map(|item| match item {
                        JsVal::Array(pair) if pair.len() >= 2 => Some(pair[1].clone()),
                        _ => None,
                    })
                    .collect(),
            ),
            "entries" => JsVal::Array(entries.clone()),
            "forEach" => {
                // 规范签名：`callback(value, key, parent)`。沙箱不支持 `this` 绑定，
                // 第二个实参（`thisArg`）被安全忽略。
                if let Some(callback) = args.first().cloned() {
                    let snapshot = entries.clone();
                    for entry in snapshot.iter() {
                        let (key, value) = match entry {
                            JsVal::Array(pair) if pair.len() >= 2 => {
                                (pair[0].clone(), pair[1].clone())
                            }
                            _ => (JsVal::Undefined, JsVal::Undefined),
                        };
                        let _ = self.invoke_value(
                            &callback,
                            vec![value, key, JsVal::Array(snapshot.clone())],
                            http_bridge,
                        )?;
                    }
                }
                JsVal::Undefined
            }
            "sort" => {
                entries.sort_by(|a, b| {
                    let key = |value: &JsVal| match value {
                        JsVal::Array(pair) => pair.first().map(JsVal::to_js_string).unwrap_or_default(),
                        _ => String::new(),
                    };
                    key(a).cmp(&key(b))
                });
                JsVal::Undefined
            }
            "delete" => {
                let key = args.first().map(JsVal::to_js_string).unwrap_or_default();
                entries.retain(|item| match item {
                    JsVal::Array(pair) if !pair.is_empty() => pair[0].to_js_string() != key,
                    _ => true,
                });
                JsVal::Undefined
            }
            "toString" => {
                let rendered = entries
                    .iter()
                    .filter_map(|item| match item {
                        JsVal::Array(pair) if pair.len() >= 2 => Some(format!(
                            "{}={}",
                            percent_encode_component(&pair[0].to_js_string()),
                            percent_encode_component(&pair[1].to_js_string())
                        )),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("&");
                JsVal::Str(rendered)
            }
            _ => JsVal::Undefined,
        };
        if let Some(global) = self.scopes.first_mut() {
            global.insert(slot.to_owned(), JsVal::Array(entries));
        }
        Ok(result)
    }

    /// 调度用户函数或宿主原生内置函数。
    fn invoke_value(
        &mut self,
        callee: &JsVal,
        args: Vec<JsVal>,
        http_bridge: &mut Option<HostHttpBridge<'_>>,
    ) -> Result<JsVal, JsHostError> {
        match callee {
            JsVal::Func(f) => self.call_js_function(f, args, http_bridge),
            JsVal::NativeFn(name) => self.call_native(name, args, http_bridge),
            _ => Ok(JsVal::Undefined),
        }
    }

    /// 执行用户自定义 JS 函数体（带深度限制、新词法作用域与参数绑定）。
    fn call_js_function(
        &mut self,
        func: &JsFunction,
        args: Vec<JsVal>,
        http_bridge: &mut Option<HostHttpBridge<'_>>,
    ) -> Result<JsVal, JsHostError> {
        if self.call_depth >= MAX_CALL_DEPTH {
            return Err(JsHostError::Interrupted);
        }
        self.call_depth += 1;
        self.scopes.push(HashMap::new());
        for (idx, param) in func.params.iter().enumerate() {
            let val = args.get(idx).cloned().unwrap_or(JsVal::Undefined);
            if param.starts_with('{') && param.ends_with('}') {
                for raw_field in param[1..param.len() - 1].split(',') {
                    let field = raw_field.trim();
                    if field.is_empty() {
                        continue;
                    }
                    let (k, local) = match field.split_once(':') {
                        Some((a, b)) => (a.trim(), b.trim()),
                        None => (field, field),
                    };
                    self.define_var(local.to_owned(), get_property(&val, k));
                }
            } else {
                self.define_var(param.clone(), val);
            }
        }
        let res = (|| {
            let tokens = tokenize(&func.body_src)?;
            let mut cursor = 0;
            if func.is_expr_body {
                let v = self.eval_expr(&tokens, &mut cursor, http_bridge)?;
                Ok(v)
            } else {
                match self.exec_block(&tokens, &mut cursor, false, http_bridge)? {
                    VmFlow::Return(v) => Ok(v),
                    VmFlow::Throw(err) => Err(JsHostError::Runtime(err.to_js_string())),
                    _ => Ok(JsVal::Undefined),
                }
            }
        })();
        self.scopes.pop();
        self.call_depth -= 1;

        match res {
            Ok(val) if func.is_async => Ok(match val {
                p @ JsVal::Promise { .. } => p,
                other => JsVal::Promise {
                    resolved: true,
                    value: Box::new(other),
                },
            }),
            other => other,
        }
    }

    /// 执行沙箱暴露的受限原生宿主 API（绝不暴露 fs / process / child_process）。
    fn call_native(
        &mut self,
        name: &str,
        args: Vec<JsVal>,
        http_bridge: &mut Option<HostHttpBridge<'_>>,
    ) -> Result<JsVal, JsHostError> {
        if let Some(id)=name.strip_prefix("lx.request.cancel:").and_then(|s|s.parse::<u64>().ok()){
            if let Some(req)=self.pending_http.iter_mut().find(|item|item.id==id){req.cancelled=true;}
            return Ok(JsVal::Undefined);
        }
        if let Some(key)=name.strip_prefix("promise.resolve_slot:").or_else(||name.strip_prefix("promise.reject_slot:")){
            let sibling=if key.starts_with("__p_res_"){key.replacen("__p_res_","__p_rej_",1)}
                else{key.replacen("__p_rej_","__p_res_",1)};
            // A settled promise ignores subsequent callbacks, even when resolved with undefined.
            if matches!(self.get_var(key),JsVal::Undefined) && matches!(self.get_var(&sibling),JsVal::Undefined){
                let value=args.into_iter().next().unwrap_or(JsVal::Undefined);
                self.assign_var(key,JsVal::Array(vec![value]));
            }
            return Ok(JsVal::Undefined);
        }

        match name {
            "lx.on" => {
                let event = args.first().map(JsVal::to_js_string).unwrap_or_default();
                if event == "request" {
                    if let Some(JsVal::Func(handler)) = args.get(1) {
                        self.handler_scope=self.snapshot_local_scopes();
                        self.request_handler = Some(handler.clone());
                    }
                }
                Ok(JsVal::Undefined)
            }
            "lx.send" => {
                let event = args.first().map(JsVal::to_js_string).unwrap_or_default();
                if event == "updateAlert" {
                    let info = args.get(1).map(JsVal::to_json).unwrap_or(Value::Null);
                    let log = info["log"].as_str().unwrap_or_default().chars()
                        .filter(|c| !c.is_control() || *c == '\n').take(4096).collect();
                    let update_url = info["updateUrl"].as_str().filter(|s|s.len()<=2048)
                        .and_then(|s|url::Url::parse(s).ok())
                        .filter(|url|matches!(url.scheme(),"http"|"https") && url.has_host()
                            && url.username().is_empty() && url.password().is_none())
                        .map(|url|url.to_string()).unwrap_or_default();
                    self.update_alert = Some(gh_protocol::MusicUpdateAlert{ log, update_url });
                    self.alert_deadline.get_or_insert_with(||Instant::now()+Duration::from_millis(1500));
                }
                if event == "inited" && self.inited_sources.is_empty() {
                    if let Some(data) = args.get(1) {
                        let json_data = data.to_json();
                        if let Some(srcs) = json_data.get("sources").and_then(Value::as_object) {
                            if srcs.len()>32 {return Err(JsHostError::Runtime("too many platforms".into()));}
                            for (plat, cfg) in srcs {
                                if plat.is_empty() || plat.len()>40 || plat.chars().any(char::is_whitespace) || !cfg.is_object(){
                                    return Err(JsHostError::Runtime("invalid platform declaration".into()));
                                }
                                let actions=cfg["actions"].as_array().map(Vec::as_slice).unwrap_or_default();
                                let qualities=cfg["qualitys"].as_array().map(Vec::as_slice).unwrap_or_default();
                                if actions.len()>16 || qualities.len()>20{
                                    return Err(JsHostError::Runtime("too many platform capabilities".into()));
                                }
                                let actions: Vec<_>=actions.iter().filter_map(Value::as_str)
                                    .filter(|a|matches!(*a,"musicUrl"|"musicSearch"|"lyric"|"pic"))
                                    .map(str::to_owned).collect();
                                if actions.is_empty(){continue;}
                                let qualitys=qualities.iter().filter_map(Value::as_str).map(str::trim)
                                    .filter(|q|matches!(q.to_ascii_lowercase().as_str(),
                                        "standard"|"128k"|"192k"|"hq"|"320k"|"sq"|"flac"|"hires"|
                                        "flac24bit"|"24bit"|"hr"|"atmos"|"atmos_plus"|"master"|"jymaster"))
                                    .map(str::to_owned).collect();
                                self.inited_sources.insert(
                                    plat.clone(),
                                    MusicPlatformCaps { actions, qualitys },
                                );
                            }
                        }
                    }
                }
                Ok(JsVal::Promise {
                    resolved: true,
                    value: Box::new(JsVal::Undefined),
                })
            }
            "lx.request" => {
                if self.pending_http.len()>=MAX_HTTP_CALLS {return Err(JsHostError::Runtime("too many pending requests".into()));}
                let url=args.first().map(JsVal::to_js_string).unwrap_or_default();
                let (options,callback)=match (args.get(1),args.get(2)){
                    (opts,Some(cb @ (JsVal::Func(_)|JsVal::NativeFn(_))))=>(opts.cloned().unwrap_or(JsVal::Null),cb.clone()),
                    (Some(cb @ (JsVal::Func(_)|JsVal::NativeFn(_))),_)=>(JsVal::Null,cb.clone()),
                    _=>return Err(JsHostError::Runtime("request callback required".into())),
                };
                let id=self.next_timer_id;
                self.next_timer_id=self.next_timer_id.wrapping_add(1);
                let captured=self.snapshot_local_scopes();
                self.pending_http.push_back(crate::vm_models::PendingHttp{id,url,options,callback,captured,cancelled:false});
                Ok(JsVal::NativeFn(format!("lx.request.cancel:{id}")))
            }
            "console.log" | "console.warn" | "console.error" | "console.info" | "console.debug" |
            "console.group" | "console.table" | "console.dir" | "console.trace" | "console.assert" => {
                if self.console.len() < 64 {
                    let line = args
                        .iter()
                        .map(JsVal::to_js_string)
                        .collect::<Vec<_>>()
                        .join(" ");
                    self.console.push(line.chars().take(1024).collect());
                }
                Ok(JsVal::Undefined)
            }
            "JSON.stringify" => {
                let s = args
                    .first()
                    .map(|v| v.to_json().to_string())
                    .unwrap_or_else(|| "null".into());
                Ok(JsVal::Str(s))
            }
            "JSON.parse" => {
                let raw = args.first().map(JsVal::to_js_string).unwrap_or_default();
                let parsed: Value = serde_json::from_str(&raw)
                    .map_err(|e| JsHostError::Runtime(format!("JSON.parse: {e}")))?;
                Ok(JsVal::from_json(&parsed))
            }
            "Promise.resolve" => Ok(JsVal::Promise {
                resolved: true,
                value: Box::new(args.into_iter().next().unwrap_or(JsVal::Undefined)),
            }),
            "Promise.reject" => Ok(JsVal::Promise {
                resolved: false,
                value: Box::new(args.into_iter().next().unwrap_or(JsVal::Undefined)),
            }),
            "Promise.any" => {
                let values = match args.first() { Some(JsVal::Array(v)) => v, _ => return Ok(JsVal::Promise { resolved: false, value: Box::new(JsVal::Str("AggregateError".into())) }) };
                if let Some(value) = values.iter().find(|v| !matches!(v, JsVal::Promise { resolved: false, .. })) {
                    let value = match value { JsVal::Promise { value, .. } => (**value).clone(), other => other.clone() };
                    Ok(JsVal::Promise { resolved: true, value: Box::new(value) })
                } else { Ok(JsVal::Promise { resolved: false, value: Box::new(JsVal::Str("AggregateError".into())) }) }
            }
            "buffer.from" => {
                if let Some(JsVal::Array(items)) = args.first() {
                    let bytes = items
                        .iter()
                        .map(|value| value.to_number().clamp(0.0, 255.0) as u8)
                        .collect::<Vec<u8>>();
                    return Ok(JsVal::Bytes(bytes));
                }
                if let Some(JsVal::Bytes(bytes)) = args.first() {
                    return Ok(JsVal::Bytes(bytes.clone()));
                }
                let data = args.first().map(JsVal::to_js_string).unwrap_or_default();
                let enc = args
                    .get(1)
                    .map(JsVal::to_js_string)
                    .unwrap_or_else(|| "utf8".into());
                let bytes = buffer_from(&data, &enc).map_err(JsHostError::Runtime)?;
                Ok(JsVal::Bytes(bytes))
            }
            "buffer.alloc" => {
                let size = args.first().map(|v| v.to_number().max(0.0) as usize).unwrap_or(0).min(2 << 20);
                let fill = args.get(1).map(|v| v.to_number().clamp(0.0, 255.0) as u8).unwrap_or(0);
                Ok(JsVal::Bytes(vec![fill; size]))
            }
            "buffer.concat" => {
                let mut out = Vec::new();
                let total=args.get(1).map(|v|v.to_number().max(0.0) as usize);
                if total.is_some_and(|n|n>2<<20){return Err(JsHostError::Runtime("Buffer.concat exceeds sandbox limit".into()));}
                if let Some(JsVal::Array(items))=args.first(){
                    for item in items{
                        if let JsVal::Bytes(bytes)=item{
                            let n=bytes.len().min(total.unwrap_or(usize::MAX).saturating_sub(out.len()));
                            if out.len()+n>2<<20{return Err(JsHostError::Runtime("Buffer.concat exceeds sandbox limit".into()));}
                            out.extend_from_slice(&bytes[..n]);
                        }
                    }
                }
                if let Some(size)=total {out.resize(size,0);}
                Ok(JsVal::Bytes(out))
            }
            "buffer.isBuffer" => Ok(JsVal::Bool(matches!(args.first(), Some(JsVal::Bytes(_))))),
            "buffer.bufToString" => {
                let bytes = match args.first() {
                    Some(JsVal::Bytes(b)) => b.clone(),
                    Some(other) => other.to_js_string().into_bytes(),
                    None => Vec::new(),
                };
                let enc = args
                    .get(1)
                    .map(JsVal::to_js_string)
                    .unwrap_or_else(|| "utf8".into());
                let text = buffer_to_string(&bytes, &enc).map_err(JsHostError::Runtime)?;
                Ok(JsVal::Str(text))
            }
            "crypto.md5" => {
                let data = args.first().map(JsVal::to_js_string).unwrap_or_default();
                Ok(JsVal::Str(md5_hex(data.as_bytes())))
            }
            "crypto.sha256" => {
                let data = args.first().map(JsVal::to_js_string).unwrap_or_default();
                Ok(JsVal::Str(sha256_hex_bytes(data.as_bytes())))
            }
            "crypto.randomBytes" => {
                let n = args
                    .first()
                    .map(|v| (v.to_number().max(0.0) as usize).min(4096))
                    .unwrap_or(16);
                let mut out = vec![0u8; n];
                rand::thread_rng().fill_bytes(&mut out);
                Ok(JsVal::Bytes(out))
            }
            "crypto.rsaEncrypt" => {
                let plaintext = match args.first() {
                    Some(JsVal::Bytes(b)) => b.clone(),
                    Some(other) => other.to_js_string().into_bytes(),
                    None => Vec::new(),
                };
                let key = args.get(1).map(JsVal::to_js_string).unwrap_or_default();
                let no_padding = args
                    .get(2)
                    .map(|v| {
                        let s = v.to_js_string().to_ascii_lowercase();
                        s == "nopadding" || s == "none" || matches!(v, JsVal::Bool(false))
                    })
                    .unwrap_or(false);
                let encrypted = rsa_public_encrypt(&plaintext, &key, no_padding)
                    .map_err(JsHostError::Runtime)?;
                Ok(JsVal::Bytes(encrypted))
            }
            "zlib.deflate" => {
                let data = match args.first() {
                    Some(JsVal::Bytes(b)) => b.clone(),
                    Some(other) => other.to_js_string().into_bytes(),
                    None => Vec::new(),
                };
                let out = zlib_deflate(&data).map_err(JsHostError::Runtime)?;
                Ok(JsVal::Bytes(out))
            }
            "zlib.inflate" => {
                let data = match args.first() {
                    Some(JsVal::Bytes(b)) => b.clone(),
                    Some(other) => other.to_js_string().into_bytes(),
                    None => Vec::new(),
                };
                let out = zlib_inflate(&data).map_err(JsHostError::Runtime)?;
                Ok(JsVal::Bytes(out))
            }
            "encodeURIComponent" => {
                let raw = args.first().map(JsVal::to_js_string).unwrap_or_default();
                Ok(JsVal::Str(percent_encode_component(&raw)))
            }
            "decodeURIComponent" => {
                let raw = args.first().map(JsVal::to_js_string).unwrap_or_default();
                Ok(JsVal::Str(percent_decode_component(&raw)))
            }
            "btoa" => {
                let raw = args.first().map(JsVal::to_js_string).unwrap_or_default();
                Ok(JsVal::Str(BASE64_STD.encode(raw.as_bytes())))
            }
            "atob" => {
                let raw = args.first().map(JsVal::to_js_string).unwrap_or_default();
                let bytes = BASE64_STD
                    .decode(raw.trim())
                    .map_err(|e| JsHostError::Runtime(format!("atob: {e}")))?;
                Ok(JsVal::Str(String::from_utf8_lossy(&bytes).into_owned()))
            }
            "Date.now" => Ok(JsVal::Number(gh_protocol::now_unix_ms() as f64)),
            "Math.floor" => Ok(JsVal::Number(
                args.first().map(JsVal::to_number).unwrap_or(0.0).floor(),
            )),
            "Math.ceil" => Ok(JsVal::Number(
                args.first().map(JsVal::to_number).unwrap_or(0.0).ceil(),
            )),
            "Math.round" => Ok(JsVal::Number(
                args.first().map(JsVal::to_number).unwrap_or(0.0).round(),
            )),
            "Math.abs" => Ok(JsVal::Number(
                args.first().map(JsVal::to_number).unwrap_or(0.0).abs(),
            )),
            "Math.random" => {
                let mut buf = [0u8; 8];
                rand::thread_rng().fill_bytes(&mut buf);
                let raw = u64::from_le_bytes(buf) >> 11;
                Ok(JsVal::Number((raw as f64) / ((1u64 << 53) as f64)))
            }
            "Object.keys" => match args.first() {
                Some(JsVal::Object(m)) => Ok(JsVal::Array(
                    m.keys().map(|k| JsVal::Str(k.clone())).collect(),
                )),
                _ => Ok(JsVal::Array(Vec::new())),
            },
            "Object.hasOwn" => {
                let key = args.get(1).map(JsVal::to_js_string).unwrap_or_default();
                Ok(JsVal::Bool(matches!(args.first(), Some(JsVal::Object(map)) if map.contains_key(&key))))
            }
            "Array.isArray" => Ok(JsVal::Bool(matches!(args.first(), Some(JsVal::Array(_))))),
            "TextEncoder" => Ok(JsVal::Object(BTreeMap::from([("encode".into(), JsVal::NativeFn("TextEncoder.encode".into()))]))),
            "TextDecoder" => Ok(JsVal::Object(BTreeMap::from([("decode".into(), JsVal::NativeFn("TextDecoder.decode".into()))]))),
            "TextEncoder.encode" => Ok(JsVal::Bytes(args.first().map(JsVal::to_js_string).unwrap_or_default().into_bytes())),
            "TextDecoder.decode" => Ok(JsVal::Str(match args.first() { Some(JsVal::Bytes(b)) => String::from_utf8_lossy(b).into_owned(), Some(v) => v.to_js_string(), None => String::new() })),
            "String" => Ok(JsVal::Str(
                args.first().map(JsVal::to_js_string).unwrap_or_default(),
            )),
            "Number" => Ok(JsVal::Number(
                args.first().map(JsVal::to_number).unwrap_or(0.0),
            )),
            "Boolean" => Ok(JsVal::Bool(
                args.first().map(JsVal::is_truthy).unwrap_or(false),
            )),
            "parseInt" => {
                let s = args.first().map(JsVal::to_js_string).unwrap_or_default();
                let radix = args
                    .get(1)
                    .map(|v| v.to_number() as u32)
                    .filter(|r| (2..=36).contains(r))
                    .unwrap_or(10);
                let n = i64::from_str_radix(s.trim(), radix)
                    .map(|v| v as f64)
                    .unwrap_or(f64::NAN);
                Ok(JsVal::Number(n))
            }
            "setTimeout" => {
                if self.timers.len() >= self.max_timers {
                    return Err(JsHostError::Runtime("too many active timers".into()));
                }
                let id = self.next_timer_id;
                self.next_timer_id += 1;
                if let Some(cb) = args.first().cloned() {
                    let delay_ms = args
                        .get(1)
                        .map(|v| {
                            let n = v.to_number();
                            if n.is_finite() && n > 0.0 {
                                (n as u64).min(10_000)
                            } else {
                                0
                            }
                        })
                        .unwrap_or(0);
                    let captured = self.snapshot_local_scopes();
                    self.timers.push(VmTimerEntry {
                        id,
                        due_at: Instant::now() + Duration::from_millis(delay_ms),
                        interval_ms: None,
                        callback: cb,
                        captured,
                        cancelled: false,
                    });
                }
                Ok(JsVal::Number(id as f64))
            }
            "setInterval" => {
                if self.timers.len() >= self.max_timers {
                    return Err(JsHostError::Runtime("too many active timers".into()));
                }
                let id = self.next_timer_id;
                self.next_timer_id += 1;
                if let Some(cb) = args.first().cloned() {
                    let interval_ms = args
                        .get(1)
                        .map(|v| {
                            let n = v.to_number();
                            if n.is_finite() && n >= 1.0 {
                                (n as u64).clamp(1, 10_000)
                            } else {
                                1
                            }
                        })
                        .unwrap_or(1);
                    let captured = self.snapshot_local_scopes();
                    self.timers.push(VmTimerEntry {
                        id,
                        due_at: Instant::now() + Duration::from_millis(interval_ms),
                        interval_ms: Some(interval_ms),
                        callback: cb,
                        captured,
                        cancelled: false,
                    });
                }
                Ok(JsVal::Number(id as f64))
            }
            "clearTimeout" | "clearInterval" => {
                let target_id = args.first().map(|v| v.to_number() as u64).unwrap_or(0);
                for t in &mut self.timers {
                    if t.id == target_id {
                        t.cancelled = true;
                    }
                }
                Ok(JsVal::Undefined)
            }
            "queueMicrotask" => {
                if self.microtasks.len() >= 256 {
                    return Err(JsHostError::Runtime("microtask queue overflow".into()));
                }
                if let Some(cb) = args.first().cloned() {
                    let captured = self.snapshot_local_scopes();
                    self.microtasks.push_back((cb, captured));
                }
                Ok(JsVal::Undefined)
            }
            "fetch" => {
                let url = args.first().map(JsVal::to_js_string).unwrap_or_default();
                let opts = args.get(1).cloned().unwrap_or(JsVal::Null);
                let response=vm_http_request(&url,&opts,http_bridge);
                match response {
                    Ok(resp) => {
                        let mut resp_obj = BTreeMap::new();
                        resp_obj.insert("__kind".into(), JsVal::Str("Response".into()));
                        resp_obj.insert("status".into(), JsVal::Number(resp.status_code as f64));
                        resp_obj.insert(
                            "ok".into(),
                            JsVal::Bool((200..300).contains(&resp.status_code)),
                        );
                        let mut hdr_map = BTreeMap::new();
                        for (k, v) in resp.headers {
                            hdr_map.insert(k, JsVal::Str(v));
                        }
                        resp_obj.insert("headers".into(), JsVal::Object(hdr_map));
                        let body_text=String::from_utf8_lossy(&resp.body_bytes).into_owned();
                        resp_obj.insert("__body_text".into(), JsVal::Str(body_text));
                        resp_obj.insert("__body_bytes".into(), JsVal::Bytes(resp.body_bytes));
                        resp_obj.insert("__body_json".into(), JsVal::from_json(&resp.body));
                        Ok(JsVal::Promise {
                            resolved: true,
                            value: Box::new(JsVal::Object(resp_obj)),
                        })
                    }
                    Err(err) => Ok(JsVal::Promise {
                        resolved: false,
                        value: Box::new(JsVal::Str(err)),
                    }),
                }
            }
            _ => Ok(JsVal::Undefined),
        }
    }
}

/// 在异步 Tokio 环境中运行沙箱 JS 虚拟机执行 LX 脚本的 `lx.on('request', ...)` 动态处理函数（含真实受限 HTTP 网络策略）。
pub async fn run_dynamic_lx_request(
    script: &str,
    req: &LxUrlRequest,
    policy: &ScriptNetworkPolicy,
    limits: &JsExecutionLimits,
    interrupted: Arc<AtomicBool>,
) -> Result<Value, JsHostError> {
    let (_, value) = run_lx_worker(script, Some(req), policy, limits, interrupted).await?;
    Ok(value)
}

pub async fn init_dynamic_lx_source(
    script: &str, policy: &ScriptNetworkPolicy, limits: &JsExecutionLimits,
) -> Result<crate::runtime::LxInitReport,JsHostError> {
    let (report,_) = run_lx_worker(script,None,policy,limits,Default::default()).await?;
    Ok(report)
}

async fn run_lx_worker(
    script:&str, req:Option<&LxUrlRequest>, policy:&ScriptNetworkPolicy,
    limits:&JsExecutionLimits, interrupted:Arc<AtomicBool>,
) -> Result<(crate::runtime::LxInitReport,Value),JsHostError> {
    if script.len() > limits.max_script_bytes {
        return Err(JsHostError::ScriptTooLarge { actual: script.len(), limit: limits.max_script_bytes });
    }
    // Dropping the async caller must also interrupt a running blocking VM and its network bridge.
    struct CancelVm(Option<Arc<AtomicBool>>);
    impl Drop for CancelVm {
        fn drop(&mut self) { if let Some(stop) = &self.0 { stop.store(true, Ordering::Release); } }
    }
    let mut cancel = CancelVm(Some(Arc::clone(&interrupted)));
    let budget = Duration::from_millis(if req.is_some() {limits.call_timeout_ms} else {limits.init_timeout_ms}.max(1));
    let script_owned = script.to_owned();
    let req_owned = req.cloned();
    let policy_owned = policy.clone();
    let limits_owned = limits.clone();
    let handle = tokio::runtime::Handle::current();

    let worker = tokio::task::spawn_blocking(move || {
        let mut vm = JsVmContext::new(&limits_owned, Arc::clone(&interrupted));
        let started = Instant::now();
        vm.deadline = started + budget.min(Duration::from_secs(15));
        let mut calls = 0usize;
        let mut bridge = |raw_url: &str,
                          method_str: &str,
                          headers: &[(String, String)],
                          body: Option<&[u8]>|
         -> Result<VmHttpResponse, String> {
            calls += 1;
            if calls > MAX_HTTP_CALLS {
                return Err("script exceeded maximum HTTP requests".into());
            }
            let method = reqwest::Method::from_bytes(method_str.as_bytes())
                .map_err(|_|"invalid method".to_owned())?;
            let url = raw_url.to_owned();
            let hdrs = headers.to_vec();
            let body_vec = body.map(|b| b.to_vec());
            let mut pol = policy_owned.clone();
            pol.max_response_bytes = pol.max_response_bytes.min(limits_owned.max_http_response_bytes);
            pol.timeout_ms = pol.timeout_ms.min(limits_owned.http_request_timeout_ms);
            let stop = Arc::clone(&interrupted);
            handle.block_on(async move {
                let request = pol.fetch_bytes(method, &url, &hdrs, body_vec);
                tokio::pin!(request);
                let (status, resp_hdrs, resp_bytes) = loop {
                    if stop.load(Ordering::Acquire) { return Err("interrupted".into()); }
                    if let Ok(result) = tokio::time::timeout(Duration::from_millis(50), &mut request).await {
                        break result.map_err(|e| e.to_string())?;
                    }
                };
                let parsed_body = serde_json::from_slice::<Value>(resp_bytes.strip_prefix(&[0xef,0xbb,0xbf]).unwrap_or(&resp_bytes))
                    .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&resp_bytes).into_owned()));
                let mut hmap = BTreeMap::new();
                for (k, v) in resp_hdrs.iter() {
                    if let Ok(val) = v.to_str() {
                        hmap.entry(k.as_str().to_owned()).and_modify(|previous:&mut String|{
                            previous.push_str(", ");previous.push_str(val);
                        }).or_insert_with(||val.to_owned());
                    }
                }
                Ok(VmHttpResponse {
                    status_code: status,
                    headers: hmap,
                    body: parsed_body,
                    body_bytes: resp_bytes,
                })
            })
        };

        vm.eval_script(&script_owned, Some(&mut bridge))?;
        let init_ms = started.elapsed().as_millis() as i64;
        let has_handler = vm.request_handler.is_some();
        let value = match req_owned {
            Some(req) => vm.invoke_registered_request(&req, Some(&mut bridge))?,
            None => Value::Null,
        };
        Ok((crate::runtime::LxInitReport {
            init_ms, metadata:crate::parse_lx_header_metadata(&script_owned),
            sources:vm.inited_sources, update_alert:vm.update_alert, has_handler, console:vm.console,
        },value))
    });
    let result = tokio::time::timeout(budget, worker).await.map_err(|_| JsHostError::Interrupted)?;
    cancel.0.take();
    result.map_err(|_| JsHostError::Runtime("js vm worker failed".into()))?
}

/// 将 `then`/`catch` 回调返回值归一为单层 Promise，遵循 thenable 展开语义。
fn flatten_promise(value: JsVal) -> JsVal {
    match value {
        promise @ JsVal::Promise { .. } => promise,
        other => JsVal::Promise {
            resolved: true,
            value: Box::new(other),
        },
    }
}

/// Shared request validation for both callback and fetch APIs.
fn vm_http_request(url:&str,options:&JsVal,bridge:&mut Option<HostHttpBridge<'_>>)->Result<VmHttpResponse,String>{
    let method=match get_property(options,"method"){
        JsVal::Str(s) if !s.is_empty()=>s.to_ascii_uppercase(),
        _=>"GET".to_owned(),
    };
    if !matches!(method.as_str(),"GET"|"POST"|"PUT"|"DELETE"|"HEAD"|"PATCH"|"OPTIONS"){
        return Err("unsupported HTTP method".into());
    }
    let mut headers=Vec::new();
    if let JsVal::Object(fields)=get_property(options,"headers"){
        for (key,value) in fields {
            let lower=key.to_ascii_lowercase();
            if matches!(value,JsVal::Undefined|JsVal::Null) || lower.starts_with("proxy-") ||
                matches!(lower.as_str(),"host"|"accept-encoding"|"transfer-encoding"|"content-length"|"connection"){continue;}
            headers.push((key,value.to_js_string()));
        }
    }
    let mut content_type=None;
    let body=if let JsVal::Object(form)=get_property(options,"form"){
        let mut pairs=url::form_urlencoded::Serializer::new(String::new());
        for (k,v) in form{pairs.append_pair(&k,&v.to_js_string());}
        content_type=Some("application/x-www-form-urlencoded");
        Some(pairs.finish().into_bytes())
    }else{
        match get_property(options,"body"){
            JsVal::Undefined|JsVal::Null=>None,
            JsVal::Str(s)=>Some(s.into_bytes()),
            JsVal::Bytes(b)=>Some(b),
            value=>{
                content_type=Some("application/json");
                let mut bytes=value.to_json().to_string().into_bytes();
                bytes.push(b'\n');
                Some(bytes)
            },
        }
    };
    if body.as_ref().is_some_and(|b|b.len()>2<<20){return Err("request body too large".into());}
    if let Some(mime)=content_type{
        if !headers.iter().any(|(key,_)|key.eq_ignore_ascii_case("content-type")){
            headers.push(("Content-Type".into(),mime.into()));
        }
    }
    let bridge=bridge.as_deref_mut().ok_or("network bridge disabled during static init")?;
    bridge(url,&method,&headers,body.as_deref())
}

/// Read object properties and array or buffer indexes.
fn get_property(val: &JsVal, prop: &str) -> JsVal {
    match val {
        JsVal::Object(map) => map.get(prop).cloned().unwrap_or(JsVal::Undefined),
        JsVal::Array(arr) => {
            if prop == "length" {
                JsVal::Number(arr.len() as f64)
            } else if let Ok(i) = prop.parse::<usize>() {
                arr.get(i).cloned().unwrap_or(JsVal::Undefined)
            } else {
                JsVal::Undefined
            }
        }
        JsVal::Str(s) => {
            if prop == "length" {
                JsVal::Number(s.chars().count() as f64)
            } else {
                JsVal::Undefined
            }
        }
        JsVal::Bytes(b) => {
            if matches!(prop,"length"|"byteLength"){
                JsVal::Number(b.len() as f64)
            }else{
                prop.parse::<usize>().ok().and_then(|idx|b.get(idx)).map(|n|JsVal::Number(*n as f64)).unwrap_or(JsVal::Undefined)
            }
        }
        _ => JsVal::Undefined,
    }
}

/// 执行 JS `+` 运算符（任一侧为字符串则拼接，否则做数值相加）。
fn js_add(a: JsVal, b: JsVal) -> JsVal {
    match (&a, &b) {
        (JsVal::Str(_), _) | (_, JsVal::Str(_)) => {
            JsVal::Str(format!("{}{}", a.to_js_string(), b.to_js_string()))
        }
        _ => JsVal::Number(a.to_number() + b.to_number()),
    }
}

/// 执行 JS 相等性比较。
fn js_eq(a: &JsVal, b: &JsVal) -> bool {
    match (a, b) {
        (JsVal::Undefined, JsVal::Undefined) | (JsVal::Null, JsVal::Null) => true,
        (JsVal::Bool(x), JsVal::Bool(y)) => x == y,
        (JsVal::Number(x), JsVal::Number(y)) => x == y,
        (JsVal::Str(x), JsVal::Str(y)) => x == y,
        _ => false,
    }
}

/// 执行常用 `String.prototype` 方法。
fn call_string_method(s: &str, prop: &str, args: &[JsVal]) -> JsVal {
    match prop {
        "trim" => JsVal::Str(s.trim().to_owned()),
        "toLowerCase" => JsVal::Str(s.to_lowercase()),
        "toUpperCase" => JsVal::Str(s.to_uppercase()),
        "includes" => JsVal::Bool(
            args.first()
                .map(|a| s.contains(&a.to_js_string()))
                .unwrap_or(false),
        ),
        "startsWith" => JsVal::Bool(
            args.first()
                .map(|a| s.starts_with(&a.to_js_string()))
                .unwrap_or(false),
        ),
        "endsWith" => JsVal::Bool(
            args.first()
                .map(|a| s.ends_with(&a.to_js_string()))
                .unwrap_or(false),
        ),
        "split" => {
            let sep = args.first().map(JsVal::to_js_string).unwrap_or_default();
            JsVal::Array(s.split(&sep).map(|p| JsVal::Str(p.to_owned())).collect())
        }
        "replace" => {
            let from = args.first().map(JsVal::to_js_string).unwrap_or_default();
            let to = args.get(1).map(JsVal::to_js_string).unwrap_or_default();
            JsVal::Str(s.replacen(&from, &to, 1))
        }
        "replaceAll" => {
            let from = args.first().map(JsVal::to_js_string).unwrap_or_default();
            let to = args.get(1).map(JsVal::to_js_string).unwrap_or_default();
            JsVal::Str(s.replace(&from, &to))
        }
        "slice" | "substring" => {
            let chars: Vec<char> = s.chars().collect();
            let len = chars.len() as i64;
            let raw_start = args.first().map(|v| v.to_number() as i64).unwrap_or(0);
            let raw_end = args.get(1).map(|v| v.to_number() as i64).unwrap_or(len);
            let start = if raw_start < 0 {
                (len + raw_start).max(0)
            } else {
                raw_start.min(len)
            } as usize;
            let end = if raw_end < 0 {
                (len + raw_end).max(0)
            } else {
                raw_end.min(len)
            } as usize;
            let slice: String = if start < end {
                chars[start..end].iter().collect()
            } else {
                String::new()
            };
            JsVal::Str(slice)
        }
        "indexOf" => {
            let needle = args.first().map(JsVal::to_js_string).unwrap_or_default();
            let idx = s.find(&needle).map(|i| i as f64).unwrap_or(-1.0);
            JsVal::Number(idx)
        }
        _ => JsVal::Undefined,
    }
}

/// 执行常用 `Array.prototype` 方法。
fn call_array_method(arr: &[JsVal], prop: &str, args: &[JsVal]) -> JsVal {
    match prop {
        "join" => {
            let sep = args
                .first()
                .map(JsVal::to_js_string)
                .unwrap_or_else(|| ",".into());
            JsVal::Str(
                arr.iter()
                    .map(JsVal::to_js_string)
                    .collect::<Vec<_>>()
                    .join(&sep),
            )
        }
        "includes" => {
            let target = args.first().cloned().unwrap_or(JsVal::Undefined);
            JsVal::Bool(arr.iter().any(|v| js_eq(v, &target)))
        }
        "slice" => {
            let len = arr.len();
            let start = args
                .first()
                .map(|v| (v.to_number().max(0.0) as usize).min(len))
                .unwrap_or(0);
            let end = args
                .get(1)
                .map(|v| (v.to_number().max(0.0) as usize).min(len))
                .unwrap_or(len);
            JsVal::Array(if start < end {
                arr[start..end].to_vec()
            } else {
                Vec::new()
            })
        }
        "at" => {
            let len = arr.len() as i64;
            let index = args.first().map(|v| v.to_number() as i64).unwrap_or(0);
            let index = if index < 0 { len + index } else { index };
            if index < 0 || index >= len { JsVal::Undefined } else { arr[index as usize].clone() }
        }
        _ => JsVal::Undefined,
    }
}

/// 词法分析器：将 JS 源码转换为 `Vec<VmToken>`（支持单/多行注释、字符串、模板串、运算符）。
pub fn tokenize(src: &str) -> Result<Vec<VmToken>, JsHostError> {
    let mut out = Vec::new();
    let chars: Vec<char> = src.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if ch.is_whitespace() {
            i += 1;
            continue;
        }
        // 单行注释 `// ...`
        if ch == '/' && i + 1 < chars.len() && chars[i + 1] == '/' {
            i += 2;
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        // 块注释 `/* ... */`
        if ch == '/' && i + 1 < chars.len() && chars[i + 1] == '*' {
            i += 2;
            while i + 1 < chars.len() && !(chars[i] == '*' && chars[i + 1] == '/') {
                i += 1;
            }
            i = (i + 2).min(chars.len());
            continue;
        }
        // 字符串 `'...'` / `"..."`
        if ch == '\'' || ch == '"' {
            let quote = ch;
            i += 1;
            let mut s = String::new();
            while i < chars.len() && chars[i] != quote {
                if chars[i] == '\\' && i + 1 < chars.len() {
                    i += 1;
                    match chars[i] {
                        'n' => s.push('\n'),
                        'r' => s.push('\r'),
                        't' => s.push('\t'),
                        other => s.push(other),
                    }
                } else {
                    s.push(chars[i]);
                }
                i += 1;
            }
            if i < chars.len() {
                i += 1;
            }
            out.push(VmToken::Str(s));
            continue;
        }
        // 模板字符串 `` `...` ``
        if ch == '`' {
            i += 1;
            let mut s = String::new();
            while i < chars.len() && chars[i] != '`' {
                if chars[i] == '\\' && i + 1 < chars.len() {
                    i += 1;
                    s.push(chars[i]);
                } else {
                    s.push(chars[i]);
                }
                i += 1;
            }
            if i < chars.len() {
                i += 1;
            }
            out.push(VmToken::Template(s));
            continue;
        }
        // 数值字面量
        if ch.is_ascii_digit() {
            let start = i;
            while i < chars.len() && (chars[i].is_ascii_digit() || chars[i] == '.') {
                i += 1;
            }
            let num_str: String = chars[start..i].iter().collect();
            let val = num_str.parse::<f64>().unwrap_or(0.0);
            out.push(VmToken::Number(val));
            continue;
        }
        // 标识符或关键字
        if ch.is_ascii_alphabetic() || ch == '_' || ch == '$' {
            let start = i;
            while i < chars.len()
                && (chars[i].is_ascii_alphanumeric() || chars[i] == '_' || chars[i] == '$')
            {
                i += 1;
            }
            out.push(VmToken::Ident(chars[start..i].iter().collect()));
            continue;
        }
        // 三字符运算符
        if i + 2 < chars.len() {
            let tri: String = chars[i..i + 3].iter().collect();
            if matches!(tri.as_str(), "===" | "!==") {
                out.push(VmToken::Punct(tri));
                i += 3;
                continue;
            }
        }
        // 双字符运算符
        if i + 1 < chars.len() {
            let bi: String = chars[i..i + 2].iter().collect();
            if matches!(
                bi.as_str(),
                "=>" | "==" | "!=" | "<=" | ">=" | "&&" | "||" | "??" | "?." | "+=" | "-=" | "++" | "--"
            ) {
                out.push(VmToken::Punct(bi));
                i += 2;
                continue;
            }
        }
        out.push(VmToken::Punct(ch.to_string()));
        i += 1;
    }
    out.push(VmToken::Eof);
    Ok(out)
}

/// 尝试从当前位置解析箭头函数（支持 `async? (a, { b }) => { ... }` 与 `x => expr`）。
fn try_parse_arrow_fn(tokens: &[VmToken], cursor: &mut usize) -> Option<JsFunction> {
    let mut pos = *cursor;
    let is_async = if matches!(tokens.get(pos), Some(VmToken::Ident(k)) if k == "async") {
        pos += 1;
        true
    } else {
        false
    };

    let mut params = Vec::new();
    match tokens.get(pos) {
        Some(VmToken::Ident(single)) => {
            if matches!(tokens.get(pos + 1), Some(VmToken::Punct(p)) if p == "=>") {
                params.push(single.clone());
                pos += 2;
            } else {
                return None;
            }
        }
        Some(VmToken::Punct(p)) if p == "(" => {
            pos += 1;
            let close = find_matching_delim(tokens, pos, "(", ")");
            if !matches!(tokens.get(close + 1), Some(VmToken::Punct(a)) if a == "=>") {
                return None;
            }
            params = extract_param_list(&tokens[pos..close]);
            pos = close + 2;
        }
        _ => return None,
    }

    let (body_src, is_expr_body, next_pos) = capture_fn_body(tokens, pos)?;
    *cursor = next_pos;
    Some(JsFunction {
        params,
        body_src,
        is_expr_body,
        is_async,
    })
}

/// 解析 `function name(params) { body }` 中参数列表与函数体部分。
fn parse_fn_after_name(
    tokens: &[VmToken],
    cursor: &mut usize,
    is_async: bool,
) -> Result<JsFunction, JsHostError> {
    expect_punct(tokens, cursor, "(")?;
    let close = find_matching_delim(tokens, *cursor, "(", ")");
    let params = extract_param_list(&tokens[*cursor..close]);
    *cursor = close + 1;
    let (body_src, is_expr_body, next_pos) = capture_fn_body(tokens, *cursor)
        .ok_or_else(|| JsHostError::Runtime("invalid function body".into()))?;
    *cursor = next_pos;
    Ok(JsFunction {
        params,
        body_src,
        is_expr_body,
        is_async,
    })
}

/// 从参数 Token 切片中提取形参列表（兼容 `{ source, action, info }` 对象解构形参）。
fn extract_param_list(slice: &[VmToken]) -> Vec<String> {
    let mut params = Vec::new();
    let mut i = 0;
    while i < slice.len() {
        match &slice[i] {
            VmToken::Punct(p) if p == "{" => {
                let mut depth = 1usize;
                let mut buf = String::from("{");
                i += 1;
                while i < slice.len() && depth > 0 {
                    match &slice[i] {
                        VmToken::Punct(c) if c == "{" => {
                            depth += 1;
                            buf.push('{');
                        }
                        VmToken::Punct(c) if c == "}" => {
                            depth -= 1;
                            buf.push('}');
                        }
                        VmToken::Ident(id) => {
                            buf.push_str(id);
                            buf.push(' ');
                        }
                        VmToken::Punct(c) => {
                            buf.push_str(c);
                            buf.push(' ');
                        }
                        _ => {}
                    }
                    i += 1;
                }
                params.push(buf);
            }
            VmToken::Ident(name) => {
                params.push(name.clone());
                i += 1;
            }
            _ => i += 1,
        }
    }
    params
}

/// 将函数体 Token 区间重新还原为可执行源码片段（支持 `{ ... }` 块体与单表达式箭头体）。
fn capture_fn_body(tokens: &[VmToken], start: usize) -> Option<(String, bool, usize)> {
    if matches!(tokens.get(start), Some(VmToken::Punct(p)) if p == "{") {
        let close = find_matching_delim(tokens, start + 1, "{", "}");
        let src = tokens_to_source(&tokens[start + 1..close]);
        Some((src, false, (close + 1).min(tokens.len())))
    } else {
        let mut end = start;
        let mut paren = 0usize;
        let mut brace = 0usize;
        let mut brack = 0usize;
        while end < tokens.len() {
            match &tokens[end] {
                VmToken::Eof => break,
                VmToken::Punct(p) if p == "(" => paren += 1,
                VmToken::Punct(p) if p == ")" => {
                    if paren == 0 {
                        break;
                    }
                    paren -= 1;
                }
                VmToken::Punct(p) if p == "{" => brace += 1,
                VmToken::Punct(p) if p == "}" => {
                    if brace == 0 {
                        break;
                    }
                    brace -= 1;
                }
                VmToken::Punct(p) if p == "[" => brack += 1,
                VmToken::Punct(p) if p == "]" => {
                    if brack == 0 {
                        break;
                    }
                    brack -= 1;
                }
                VmToken::Punct(p) if (p == "," || p == ";") && paren == 0 && brace == 0 && brack == 0 => {
                    break;
                }
                _ => {}
            }
            end += 1;
        }
        Some((tokens_to_source(&tokens[start..end]), true, end))
    }
}

/// 将 Token 列表重新序列化为合法 JS 文本供闭包延迟求值。
fn tokens_to_source(tokens: &[VmToken]) -> String {
    let mut out = String::new();
    for tok in tokens {
        match tok {
            VmToken::Ident(s) => {
                out.push_str(s);
                out.push(' ');
            }
            VmToken::Number(n) => {
                out.push_str(&JsVal::Number(*n).to_js_string());
                out.push(' ');
            }
            VmToken::Str(s) => {
                let escaped = serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into());
                out.push_str(&escaped);
                out.push(' ');
            }
            VmToken::Template(s) => {
                out.push('`');
                out.push_str(s);
                out.push_str("` ");
            }
            VmToken::Punct(p) => {
                out.push_str(p);
                out.push(' ');
            }
            VmToken::Eof => {}
        }
    }
    out
}

/// 查找匹配的右分隔符索引。
fn find_matching_delim(tokens: &[VmToken], start: usize, open: &str, close: &str) -> usize {
    let mut depth = 1usize;
    let mut i = start;
    while i < tokens.len() {
        if let VmToken::Punct(p) = &tokens[i] {
            if p == open {
                depth += 1;
            } else if p == close {
                depth -= 1;
                if depth == 0 {
                    return i;
                }
            }
        }
        i += 1;
    }
    tokens.len().saturating_sub(1)
}

/// 跳过一条未执行分支的语句（如未命中的 `if`/`else` 分支）。
fn skip_stmt(tokens: &[VmToken], cursor: &mut usize) {
    if matches!(tokens.get(*cursor), Some(VmToken::Punct(p)) if p == "{") {
        let close = find_matching_delim(tokens, *cursor + 1, "{", "}");
        *cursor = (close + 1).min(tokens.len());
        return;
    }
    let mut paren = 0usize;
    let mut brace = 0usize;
    while *cursor < tokens.len() {
        match &tokens[*cursor] {
            VmToken::Eof => break,
            VmToken::Punct(p) if p == "(" => paren += 1,
            VmToken::Punct(p) if p == ")" => paren = paren.saturating_sub(1),
            VmToken::Punct(p) if p == "{" => brace += 1,
            VmToken::Punct(p) if p == "}" => {
                if brace == 0 {
                    break;
                }
                brace -= 1;
            }
            VmToken::Punct(p) if p == ";" && paren == 0 && brace == 0 => {
                *cursor += 1;
                break;
            }
            _ => {}
        }
        *cursor += 1;
    }
}

/// 消费期望的标点符号，不匹配则报错。
fn expect_punct(tokens: &[VmToken], cursor: &mut usize, expected: &str) -> Result<(), JsHostError> {
    if matches!(tokens.get(*cursor), Some(VmToken::Punct(p)) if p == expected) {
        *cursor += 1;
        Ok(())
    } else {
        Err(JsHostError::Runtime(format!("expected `{expected}`")))
    }
}

/// 若当前位置为分号则消费之。
fn skip_semi(tokens: &[VmToken], cursor: &mut usize) {
    if matches!(tokens.get(*cursor), Some(VmToken::Punct(p)) if p == ";") {
        *cursor += 1;
    }
}

/// 纯 Rust RFC 1321 MD5 摘要实现（专供 `lx.utils.crypto.md5` 签名计算，无额外依赖）。
pub fn md5_hex(input: &[u8]) -> String {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5,
        9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10,
        15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613,
        0xfd469501, 0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193,
        0xa679438e, 0x49b40821, 0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d,
        0x02441453, 0xd8a1e681, 0xe7d3fbc8, 0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed,
        0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a, 0xfffa3942, 0x8771f681, 0x6d9d6122,
        0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70, 0x289b7ec6, 0xeaa127fa,
        0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665, 0xf4292244,
        0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb,
        0xeb86d391,
    ];

    let mut msg = input.to_vec();
    let bit_len = (input.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_le_bytes());

    let mut a0: u32 = 0x6745_2301;
    let mut b0: u32 = 0xefcd_ab89;
    let mut c0: u32 = 0x98ba_dcfe;
    let mut d0: u32 = 0x1032_5476;

    for chunk in msg.chunks_exact(64) {
        let mut m = [0u32; 16];
        for (idx, word) in chunk.chunks_exact(4).enumerate() {
            m[idx] = u32::from_le_bytes([word[0], word[1], word[2], word[3]]);
        }
        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | ((!b) & d), i),
                16..=31 => ((d & b) | ((!d) & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | (!d)), (7 * i) % 16),
            };
            let temp = d;
            d = c;
            c = b;
            b = b.wrapping_add(
                a.wrapping_add(f)
                    .wrapping_add(K[i])
                    .wrapping_add(m[g])
                    .rotate_left(S[i]),
            );
            a = temp;
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }

    let mut digest = [0u8; 16];
    digest[0..4].copy_from_slice(&a0.to_le_bytes());
    digest[4..8].copy_from_slice(&b0.to_le_bytes());
    digest[8..12].copy_from_slice(&c0.to_le_bytes());
    digest[12..16].copy_from_slice(&d0.to_le_bytes());
    hex::encode(digest)
}

/// 实现 `encodeURIComponent` 兼容编码。
fn percent_encode_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        if b.is_ascii_alphanumeric()
            || matches!(b, b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')')
        {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

/// 实现 `decodeURIComponent` 兼容解码。
fn percent_decode_component(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex_str) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(v) = u8::from_str_radix(hex_str, 16) {
                    out.push(v);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::{JsHostEngine, SandboxJsHost};

    #[test]
    fn dynamic_lx_script_runs_crypto_promise_and_lx_request() {
        let script = r#"
            const { EVENT_NAMES, on, send, request, utils } = globalThis.lx;
            send(EVENT_NAMES.inited, {
                sources: {
                    wy: { actions: ['musicUrl'], qualitys: ['128k', '320k', 'flac'] }
                }
            });
            on(EVENT_NAMES.request, ({ source, action, info }) => {
                const sig = utils.crypto.md5(source + ':' + info.musicInfo.id + ':' + info.type);
                return new Promise((resolve, reject) => {
                    request(`https://api.example.com/url?sig=${sig}`, { method: 'GET' }, (err, resp, body) => {
                        if (err) { reject(err.message); return; }
                        resolve(body.data.url);
                    });
                });
            });
        "#;
        let limits = JsExecutionLimits::default();
        let mut vm = JsVmContext::new(&limits, Arc::new(AtomicBool::new(false)));
        let mut seen_url = String::new();
        let mut bridge = |url: &str,
                          _method: &str,
                          _headers: &[(String, String)],
                          _body: Option<&[u8]>|
         -> Result<VmHttpResponse, String> {
            seen_url = url.to_owned();
            Ok(VmHttpResponse {
                status_code: 200,
                headers: BTreeMap::new(),
                body: json!({ "data": { "url": "https://cdn.example.com/song.flac" } }),
                body_bytes: Vec::new(),
            })
        };
        vm.eval_script(script, Some(&mut bridge)).expect("init ok");
        assert!(vm.inited_sources.contains_key("wy"));

        let req = LxUrlRequest {
            platform: "wy".into(),
            action: "musicUrl".into(),
            quality: "flac".into(),
            music_info: json!({ "id": "12345" }),
        };
        let res = vm
            .invoke_registered_request(&req, Some(&mut bridge))
            .expect("invoke ok");
        assert_eq!(res.as_str(), Some("https://cdn.example.com/song.flac"));
        assert!(seen_url.contains(&md5_hex(b"wy:12345:flac")));
    }

    #[test]
    fn infinite_loop_is_hard_interrupted_within_budget() {
        let script = r#"
            const { EVENT_NAMES, send } = globalThis.lx;
            while (true) {}
            send(EVENT_NAMES.inited, { sources: { wy: { actions: ['musicUrl'], qualitys: ['128k'] } } });
        "#;
        let host = SandboxJsHost::new();
        let err = host
            .init_source(script, &JsExecutionLimits::default())
            .expect_err("must interrupt infinite loop");
        assert!(matches!(err, JsHostError::Interrupted));
    }

    #[test]
    fn event_loop_microtask_timers_clear_and_promise_work() {
        let script = r#"
            const order = [];
            const cancelledId = setTimeout(() => { order.push('cancelled'); }, 5);
            clearTimeout(cancelledId);
            setTimeout(() => { order.push('timer'); }, 10);
            queueMicrotask(() => { order.push('micro'); });
            let ticks = 0;
            const iv = setInterval(() => {
                ticks = ticks + 1;
                order.push('iv' + ticks);
                if (ticks >= 2) {
                    clearInterval(iv);
                }
            }, 5);
            order.push('sync');
            console.log('init_done');
        "#;
        let limits = JsExecutionLimits::default();
        let mut vm = JsVmContext::new(&limits, Arc::new(AtomicBool::new(false)));
        vm.eval_script(script, None).expect("event loop ok");
        assert!(vm.timers.is_empty(), "timers must be cleaned on exit");
        assert!(vm.microtasks.is_empty(), "microtasks must be cleaned on exit");

        let order = vm.get_var("order").to_json();
        let arr: Vec<&str> = order
            .as_array()
            .expect("order array")
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert_eq!(arr[0], "sync");
        assert_eq!(arr[1], "micro");
        assert!(!arr.contains(&"cancelled"));
        assert!(arr.contains(&"timer"));
        assert!(arr.contains(&"iv1"));
        assert!(arr.contains(&"iv2"));

        // 验证 Promise 结合 setTimeout 异步 resolve。
        let async_script = r#"
            const { EVENT_NAMES, on } = globalThis.lx;
            on(EVENT_NAMES.request, async () => {
                const v = await new Promise((resolve) => {
                    setTimeout(() => resolve('delayed-url'), 8);
                });
                return v;
            });
        "#;
        let mut vm2 = JsVmContext::new(&limits, Arc::new(AtomicBool::new(false)));
        vm2.eval_script(async_script, None).expect("async init ok");
        let req = LxUrlRequest {
            platform: "wy".into(),
            action: "musicUrl".into(),
            quality: "128k".into(),
            music_info: json!({ "id": "1" }),
        };
        let out = vm2.invoke_registered_request(&req, None).expect("resolve ok");
        assert_eq!(out.as_str(), Some("delayed-url"));
    }

    #[test]
    fn fetch_url_search_params_csprng_and_rsa_encrypt_work() {
        // 构造一个 256-bit (32 bytes) 合成 PKCS#1 RSAPublicKey DER (SEQUENCE { INTEGER n, INTEGER e=65537 }) 用于验证 RSA 模幂与填充。
        let mut n = vec![0x00u8, 0xc3u8]; // 正整数前缀 0x00 + 高位 0xc3
        n.extend_from_slice(&[0x5au8; 30]);
        n.push(0x01u8); // 保证奇数模数，总共 32 字节（不含前导 0x00）
        let e = vec![0x01u8, 0x00u8, 0x01u8]; // 65537
        let mut seq_body = Vec::new();
        seq_body.push(0x02);
        seq_body.push(n.len() as u8);
        seq_body.extend_from_slice(&n);
        seq_body.push(0x02);
        seq_body.push(e.len() as u8);
        seq_body.extend_from_slice(&e);
        let mut der = vec![0x30, seq_body.len() as u8];
        der.extend_from_slice(&seq_body);
        let pem = format!(
            "-----BEGIN RSA PUBLIC KEY-----\n{}\n-----END RSA PUBLIC KEY-----",
            BASE64_STD.encode(&der)
        );

        let script = format!(
            r#"
            const {{ EVENT_NAMES, on, utils }} = globalThis.lx;
            const u = new URL('https://api.example.com:8443/v1/song?id=42&fmt=flac#top');
            u.searchParams.set('br', '320');
            const qs = u.searchParams.toString();
            const r1 = utils.buffer.bufToString(utils.crypto.randomBytes(16), 'hex');
            const r2 = utils.buffer.bufToString(utils.crypto.randomBytes(16), 'hex');
            const cipher = utils.crypto.rsaEncrypt(utils.buffer.from('hello', 'utf8'), `{pem}`);
            const cipherHex = utils.buffer.bufToString(cipher, 'hex');
            on(EVENT_NAMES.request, async () => {{
                const resp = await fetch(u.origin + u.pathname + '?' + qs);
                const data = await resp.json();
                return {{
                    url: data.url,
                    host: u.hostname,
                    port: u.port,
                    hash: u.hash,
                    ev: EVENT_NAMES.musicUrl + ':' + EVENT_NAMES.lyric + ':' + EVENT_NAMES.pic,
                    randDistinct: r1 !== r2 && r1.length === 32,
                    cipherLen: cipherHex.length
                }};
            }});
            "#
        );

        let limits = JsExecutionLimits::default();
        let mut vm = JsVmContext::new(&limits, Arc::new(AtomicBool::new(false)));
        let mut fetched_url = String::new();
        let mut bridge = |url: &str,
                          _method: &str,
                          _headers: &[(String, String)],
                          _body: Option<&[u8]>|
         -> Result<VmHttpResponse, String> {
            fetched_url = url.to_owned();
            Ok(VmHttpResponse {
                status_code: 200,
                headers: BTreeMap::new(),
                body: json!({ "url": "https://cdn.example.com/ok.flac" }),
                body_bytes: Vec::new(),
            })
        };
        vm.eval_script(&script, Some(&mut bridge)).expect("init ok");
        let req = LxUrlRequest {
            platform: "wy".into(),
            action: "musicUrl".into(),
            quality: "flac".into(),
            music_info: json!({ "id": "42" }),
        };
        let res = vm
            .invoke_registered_request(&req, Some(&mut bridge))
            .expect("invoke ok");
        assert_eq!(res["url"], "https://cdn.example.com/ok.flac");
        assert_eq!(res["host"], "api.example.com");
        assert_eq!(res["port"], "8443");
        assert_eq!(res["hash"], "#top");
        assert_eq!(res["ev"], "musicUrl:lyric:pic");
        assert_eq!(res["randDistinct"], true);
        assert_eq!(res["cipherLen"], 64); // 32-byte modulus -> 64 hex chars
        assert!(fetched_url.contains("br=320"));
    }
}
