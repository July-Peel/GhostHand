//! 基于 Boa ES2023+ 引擎的受限 JS 沙箱虚拟机实现：完整支持真实混淆 LX 音源脚本、
//! 正则/位运算/原型链/闭包/Promise/async-await/Buffer/AES/RSA/MD5/Zlib/URL/fetch 与 `globalThis.lx` 全套 API。

use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use boa_engine::builtins::promise::PromiseState;
use boa_engine::native_function::NativeFunction;
use boa_engine::object::builtins::{JsArray, JsArrayBuffer, JsFunction, JsPromise, JsTypedArray, JsUint8Array};
use boa_engine::object::JsObject;
use boa_engine::property::Attribute;
use boa_engine::{js_string, Context, JsArgs, JsError, JsNativeError, JsResult, JsValue, Source};
use gh_protocol::{MusicPlatformCaps, MusicUpdateAlert};
use rand::RngCore;
use serde_json::{json, Value};

use crate::limits::JsExecutionLimits;
use crate::lx::parse_lx_header_metadata;
use crate::network::ScriptNetworkPolicy;
use crate::polyfill::{
    aes_encrypt, buffer_from, buffer_to_string, escape_query_param, md5_hex, parse_query_params,
    parse_url_parts, sha256_hex_bytes, zlib_deflate, zlib_inflate, LX_POLYFILL_JS,
    MAX_SANDBOX_BUFFER_BYTES,
};
use crate::rsa_crypto::rsa_public_encrypt;
use crate::runtime::{JsHostError, LxInitReport, LxUrlRequest};
use crate::vm_models::{JsVmContext, PendingHttpRequest, SharedHostState, VmHttpResponse, VmTimerEntry};

/// 单帧最大循环迭代上限（足以容纳强混淆字符串数组旋转与 RC4 解密，同时迅速阻断死循环）。
const BOA_LOOP_ITERATION_LIMIT: u64 = 2_000_000;
/// 最大函数递归深度上限。
const BOA_RECURSION_LIMIT: usize = 512;
/// 虚拟机栈槽位上限。
const BOA_STACK_SIZE_LIMIT: usize = 1024 * 16;
/// 单次沙箱调用允许的最大 `lx.request` 外网请求数（对齐 Go 1.0 `sandbox_request.go`）。
const MAX_HTTP_CALLS: usize = 32;
/// 周期定时器单次运行最大触发次数（对齐 Go 1.0 `sandbox.go`）。
const MAX_INTERVAL_FIRES: u8 = 8;
/// 单次捕获的 `console.*` 日志最大条数。
const MAX_CONSOLE_LINES: usize = 64;
/// 兼容国内主流音乐接口的默认浏览器 User-Agent（对齐 Go 1.0）。
const DEFAULT_BROWSER_UA: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0.0.0 Safari/537.36";

/// 宿主提供给 `lx.request` 的同步桥接回调类型（由外层异步执行器或离线测试桩驱动）。
pub type HostHttpBridge<'a> =
    &'a mut dyn FnMut(&str, &str, &[(String, String)], Option<&[u8]>) -> Result<VmHttpResponse, String>;

/// 内部带重定向与超时参数的桥接回调类型。
type ExtendedHttpBridge<'a> = &'a mut dyn FnMut(&PendingHttpRequest) -> Result<VmHttpResponse, String>;

/// 根据编译目标与 `android-module` feature 返回默认 `lx.env` 值（修复 Linux musl 安卓模块误报 `desktop`）。
pub fn default_lx_environment() -> &'static str {
    if cfg!(any(target_os = "android", feature = "android-module")) {
        "mobile"
    } else {
        "desktop"
    }
}

/// 归一化调用方传入的 `lx.env` 环境名（仅允许 `mobile` / `desktop`，其余回退默认环境）。
pub fn normalize_lx_environment(env: &str) -> &'static str {
    match env.trim().to_ascii_lowercase().as_str() {
        "mobile" | "android" | "ios" => "mobile",
        "desktop" | "windows" | "linux" | "macos" => "desktop",
        _ => default_lx_environment(),
    }
}

/// 校验音质标识是否属于 `gh-music` / Go 1.0 支持集合（避免未知音质别名导致 `registry.rs` 整包拒收）。
fn is_supported_quality_alias(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "128k"
            | "standard"
            | "192k"
            | "320k"
            | "hq"
            | "flac"
            | "sq"
            | "hires"
            | "flac24bit"
            | "24bit"
            | "hr"
            | "atmos"
            | "atmos_plus"
            | "master"
            | "jymaster"
    )
}

impl JsVmContext {
    /// 使用默认平台环境创建带资源上限与中断标志的 Boa 沙箱上下文。
    pub fn new(limits: &JsExecutionLimits, interrupted: Arc<AtomicBool>) -> Self {
        Self::new_with_env(limits, interrupted, default_lx_environment())
    }

    /// 使用指定 `lx.env`（`"mobile"` / `"desktop"`）创建带资源上限与中断标志的 Boa 沙箱上下文。
    pub fn new_with_env(
        limits: &JsExecutionLimits,
        interrupted: Arc<AtomicBool>,
        environment: &str,
    ) -> Self {
        let mut engine = Context::default();
        let rl = engine.runtime_limits_mut();
        rl.set_loop_iteration_limit(BOA_LOOP_ITERATION_LIMIT);
        rl.set_recursion_limit(BOA_RECURSION_LIMIT);
        rl.set_stack_size_limit(BOA_STACK_SIZE_LIMIT);

        let max_ms = limits.init_timeout_ms.max(limits.call_timeout_ms).clamp(100, 30_000);
        let deadline = Instant::now() + Duration::from_millis(max_ms);
        let env_norm = normalize_lx_environment(environment).to_owned();

        let state = Rc::new(RefCell::new(SharedHostState {
            deadline,
            interrupted: Arc::clone(&interrupted),
            console: Vec::new(),
            inited_sources: BTreeMap::new(),
            init_error: None,
            update_alert: None,
            alert_deadline: None,
            has_request_handler: false,
            max_timers: limits.max_timers.min(64),
            max_http_calls: MAX_HTTP_CALLS,
            http_calls_used: 0,
            next_timer_id: 1,
            next_http_id: 1,
            timers: Vec::new(),
            pending_http: VecDeque::new(),
            draining: false,
        }));

        Self {
            engine,
            trampoline: None,
            state,
            environment: env_norm,
            deadline,
            interrupted,
            console: Vec::new(),
            inited_sources: BTreeMap::new(),
            update_alert: None,
            has_handler: false,
            timers: Vec::new(),
        }
    }

    /// 更新当前上下文的墙钟截止时刻并同步至共享宿主状态。
    pub fn set_deadline(&mut self, deadline: Instant) {
        self.deadline = deadline;
        self.state.borrow_mut().deadline = deadline;
    }

    /// 返回脚本是否已通过 `lx.on('request', ...)` 注册动态请求处理器。
    pub fn has_request_handler(&self) -> bool {
        self.has_handler || self.state.borrow().has_request_handler
    }

    /// 在 Boa 上下文中读取顶层全局表达式并转换为 JSON（供单元测试与调试检查）。
    pub fn eval_global_json(&mut self, expr: &str) -> Option<Value> {
        let val = self.engine.eval(Source::from_bytes(expr)).ok()?;
        val.to_json(&mut self.engine).ok().flatten()
    }

    /// 清理所有未决定时器与未完成 HTTP 请求，并同步公开快照字段，确保退出零泄漏。
    pub fn cleanup_event_loop(&mut self) {
        self.state.borrow_mut().draining = true;
        if let Some(trampoline) = self.trampoline.clone() {
            if let Ok(drain_val) = trampoline.get(js_string!("drainCancelledHttp"), &mut self.engine) {
                if let Some(drain_fn) = drain_val.as_object().and_then(|o| JsFunction::from_object(o.clone())) {
                    let _ = drain_fn.call(&JsValue::undefined(), &[], &mut self.engine);
                    let _ = self.engine.run_jobs();
                }
            }
        }
        {
            let mut st = self.state.borrow_mut();
            st.timers.clear();
            st.pending_http.clear();
            st.draining = false;
        }
        self.sync_public_fields();
    }

    /// 将 `SharedHostState` 中的结果同步到 `JsVmContext` 公开字段。
    fn sync_public_fields(&mut self) {
        let st = self.state.borrow();
        self.console = st.console.clone();
        self.inited_sources = st.inited_sources.clone();
        self.update_alert = st.update_alert.clone();
        self.has_handler = st.has_request_handler;
        self.timers = st.timers.clone();
    }

    /// 检查墙钟超时与外部原子中断标志。
    fn check_budget(&self) -> Result<(), JsHostError> {
        if self.interrupted.load(Ordering::Acquire) || Instant::now() >= self.deadline {
            return Err(JsHostError::Interrupted);
        }
        Ok(())
    }

    /// 注入 `globalThis.lx` 元数据、原生宿主桥接函数与 `LX_POLYFILL_JS` 兼容层。
    fn install_lx_environment(&mut self, script: &str) -> Result<(), JsHostError> {
        if self.trampoline.is_some() {
            return Ok(());
        }
        self.state.borrow_mut().deadline = self.deadline;

        let meta = parse_lx_header_metadata(script);
        let lx_init_json = json!({
            "version": "2.0.0",
            "env": self.environment,
            "currentScriptInfo": {
                "name": meta.name,
                "description": meta.description,
                "version": meta.version,
                "author": meta.author,
                "homepage": meta.homepage,
                "repository": meta.repository,
                "update_url": meta.update_url,
                "rawScript": script,
            },
            "EVENT_NAMES": {
                "request": "request",
                "inited": "inited",
                "updateAlert": "updateAlert",
                "musicUrl": "musicUrl",
                "lyric": "lyric",
                "pic": "pic",
                "musicSearch": "musicSearch",
            }
        });
        let lx_val = JsValue::from_json(&lx_init_json, &mut self.engine)
            .map_err(|e| map_boa_error(&e, &mut self.engine))?;
        self.engine
            .register_global_property(js_string!("lx"), lx_val, Attribute::all())
            .map_err(|e| map_boa_error(&e, &mut self.engine))?;

        // SAFETY: `SharedHostState` 仅包含纯 Rust 数据，不包含任何 Boa GC 托管对象（无 `Trace` 字段）。
        // 因此通过 `NativeFunction::from_closure` 捕获 `Rc<RefCell<SharedHostState>>` 不存在 GC 悬垂风险。
        let register_native = |engine: &mut Context,
                               name: &str,
                               len: usize,
                               func: NativeFunction|
         -> Result<(), JsHostError> {
            engine
                .register_global_builtin_callable(js_string!(name), len, func)
                .map_err(|e| map_boa_error(&e, engine))
        };

        // 1. __gh_log(text)
        {
            let st = Rc::clone(&self.state);
            let f = unsafe {
                NativeFunction::from_closure(move |_this, args, ctx| {
                    ensure_not_interrupted(&st)?;
                    let text = args.get_or_undefined(0).to_string(ctx)?.to_std_string_lossy();
                    let mut guard = st.borrow_mut();
                    if guard.console.len() >= MAX_CONSOLE_LINES {
                        guard.console.remove(0);
                    }
                    guard.console.push(truncate_chars(&text, 1024));
                    Ok(JsValue::undefined())
                })
            };
            register_native(&mut self.engine, "__gh_log", 1, f)?;
        }

        // 2. __gh_parseURL(raw, base)
        {
            let st = Rc::clone(&self.state);
            let f = unsafe {
                NativeFunction::from_closure(move |_this, args, ctx| {
                    ensure_not_interrupted(&st)?;
                    let raw = args.get_or_undefined(0).to_string(ctx)?.to_std_string_lossy();
                    let base = args.get_or_undefined(1).to_string(ctx)?.to_std_string_lossy();
                    let parts = parse_url_parts(&raw, &base)
                        .map_err(|e| JsNativeError::typ().with_message(e))?;
                    JsValue::from_json(&parts, ctx)
                })
            };
            register_native(&mut self.engine, "__gh_parseURL", 2, f)?;
        }

        // 3. __gh_params(text)
        {
            let st = Rc::clone(&self.state);
            let f = unsafe {
                NativeFunction::from_closure(move |_this, args, ctx| {
                    ensure_not_interrupted(&st)?;
                    let text = args.get_or_undefined(0).to_string(ctx)?.to_std_string_lossy();
                    let pairs: Vec<Value> = parse_query_params(&text)
                        .into_iter()
                        .map(|(k, v)| json!([k, v]))
                        .collect();
                    JsValue::from_json(&Value::Array(pairs), ctx)
                })
            };
            register_native(&mut self.engine, "__gh_params", 1, f)?;
        }

        // 4. __gh_escapeParam(text)
        {
            let f = NativeFunction::from_copy_closure(|_this, args, ctx| {
                let text = args.get_or_undefined(0).to_string(ctx)?.to_std_string_lossy();
                Ok(js_string!(escape_query_param(&text)).into())
            });
            register_native(&mut self.engine, "__gh_escapeParam", 1, f)?;
        }

        // 5. __gh_decode(str, encoding) -> Uint8Array
        {
            let st = Rc::clone(&self.state);
            let f = unsafe {
                NativeFunction::from_closure(move |_this, args, ctx| {
                    ensure_not_interrupted(&st)?;
                    let input = args.get_or_undefined(0).to_string(ctx)?.to_std_string_lossy();
                    let enc = args.get_or_undefined(1).to_string(ctx)?.to_std_string_lossy();
                    let bytes = buffer_from(&input, &enc)
                        .map_err(|e| JsNativeError::typ().with_message(e))?;
                    Ok(JsUint8Array::from_iter(bytes, ctx)?.into())
                })
            };
            register_native(&mut self.engine, "__gh_decode", 2, f)?;
        }

        // 6. __gh_encode(bytes, encoding) -> string
        {
            let st = Rc::clone(&self.state);
            let f = unsafe {
                NativeFunction::from_closure(move |_this, args, ctx| {
                    ensure_not_interrupted(&st)?;
                    let bytes = js_value_to_bytes(args.get_or_undefined(0), ctx)?;
                    let enc = if args.get_or_undefined(1).is_undefined() {
                        "utf8".to_owned()
                    } else {
                        args.get_or_undefined(1).to_string(ctx)?.to_std_string_lossy()
                    };
                    let out = buffer_to_string(&bytes, &enc)
                        .map_err(|e| JsNativeError::typ().with_message(e))?;
                    Ok(js_string!(out).into())
                })
            };
            register_native(&mut self.engine, "__gh_encode", 2, f)?;
        }

        // 7. __gh_timeout(delayMs, repeating) -> id
        {
            let st = Rc::clone(&self.state);
            let f = unsafe {
                NativeFunction::from_closure(move |_this, args, ctx| {
                    ensure_not_interrupted(&st)?;
                    let mut guard = st.borrow_mut();
                    if guard.draining {
                        return Ok(JsValue::new(0));
                    }
                    let active_count = guard.timers.iter().filter(|t| !t.cancelled).count();
                    if active_count >= guard.max_timers {
                        return Err(JsNativeError::typ().with_message("too many timers").into());
                    }
                    let raw_delay = args.get_or_undefined(0).to_number(ctx).unwrap_or(0.0);
                    let repeating = args.get_or_undefined(1).to_boolean();
                    let delay_ms = if raw_delay.is_finite() && raw_delay > 0.0 {
                        (raw_delay as u64).clamp(4, 15_000)
                    } else {
                        4
                    };
                    let id = guard.next_timer_id;
                    guard.next_timer_id += 1;
                    guard.timers.push(VmTimerEntry {
                        id,
                        due_at: Instant::now() + Duration::from_millis(delay_ms),
                        interval_ms: repeating.then_some(delay_ms),
                        fired_count: 0,
                        cancelled: false,
                    });
                    Ok(JsValue::new(id as f64))
                })
            };
            register_native(&mut self.engine, "__gh_timeout", 2, f)?;
        }

        // 8. __gh_clearTimeout(id)
        {
            let st = Rc::clone(&self.state);
            let f = unsafe {
                NativeFunction::from_closure(move |_this, args, ctx| {
                    let id = args.get_or_undefined(0).to_number(ctx).unwrap_or(0.0) as u64;
                    let mut guard = st.borrow_mut();
                    for timer in &mut guard.timers {
                        if timer.id == id {
                            timer.cancelled = true;
                        }
                    }
                    Ok(JsValue::undefined())
                })
            };
            register_native(&mut self.engine, "__gh_clearTimeout", 1, f)?;
        }

        // 9. __gh_httpRequest(url, options, binaryBody) -> id
        {
            let st = Rc::clone(&self.state);
            let f = unsafe {
                NativeFunction::from_closure(move |_this, args, ctx| {
                    ensure_not_interrupted(&st)?;
                    let url = args.get_or_undefined(0).to_string(ctx)?.to_std_string_lossy();
                    let opts_val = args.get_or_undefined(1);
                    let bin_val = args.get_or_undefined(2);
                    let binary_body = if bin_val.is_null_or_undefined() {
                        None
                    } else {
                        Some(js_value_to_bytes(bin_val, ctx)?)
                    };

                    let parsed = parse_http_request_options(&url, opts_val, binary_body, ctx)?;
                    let mut guard = st.borrow_mut();
                    if guard.http_calls_used >= guard.max_http_calls {
                        return Err(JsNativeError::typ()
                            .with_message("too many HTTP requests")
                            .into());
                    }
                    let id = guard.next_http_id;
                    guard.next_http_id += 1;
                    if !guard.draining {
                        guard.http_calls_used += 1;
                        guard.pending_http.push_back(PendingHttpRequest {
                            id,
                            url: parsed.url,
                            method: parsed.method,
                            headers: parsed.headers,
                            body: parsed.body,
                            max_redirects: parsed.max_redirects,
                            timeout_ms: parsed.timeout_ms,
                            cancelled: false,
                        });
                    }
                    Ok(JsValue::new(id as f64))
                })
            };
            register_native(&mut self.engine, "__gh_httpRequest", 3, f)?;
        }

        // 10. __gh_cancelHttp(id)
        {
            let st = Rc::clone(&self.state);
            let f = unsafe {
                NativeFunction::from_closure(move |_this, args, ctx| {
                    let id = args.get_or_undefined(0).to_number(ctx).unwrap_or(0.0) as u64;
                    let mut guard = st.borrow_mut();
                    for req in &mut guard.pending_http {
                        if req.id == id {
                            req.cancelled = true;
                        }
                    }
                    Ok(JsValue::undefined())
                })
            };
            register_native(&mut self.engine, "__gh_cancelHttp", 1, f)?;
        }

        // 11. __gh_setHasHandler(flag)
        {
            let st = Rc::clone(&self.state);
            let f = unsafe {
                NativeFunction::from_closure(move |_this, args, _ctx| {
                    st.borrow_mut().has_request_handler = args.get_or_undefined(0).to_boolean();
                    Ok(JsValue::undefined())
                })
            };
            register_native(&mut self.engine, "__gh_setHasHandler", 1, f)?;
        }

        // 12. __gh_sendEvent(event, data)
        {
            let st = Rc::clone(&self.state);
            let f = unsafe {
                NativeFunction::from_closure(move |_this, args, ctx| {
                    ensure_not_interrupted(&st)?;
                    let event = args.get_or_undefined(0).to_string(ctx)?.to_std_string_lossy();
                    let data = args.get_or_undefined(1);
                    match event.as_str() {
                        "inited" => {
                            let mut guard = st.borrow_mut();
                            if guard.inited_sources.is_empty() && guard.init_error.is_none() {
                                match parse_inited_sources(data, ctx) {
                                    Ok(sources) => guard.inited_sources = sources,
                                    Err(err) => guard.init_error = Some(err),
                                }
                            }
                        }
                        "updateAlert" => {
                            let mut log_str = String::new();
                            let mut update_url = String::new();
                            if let Some(obj) = data.as_object() {
                                if let Ok(v) = obj.get(js_string!("log"), ctx) {
                                    if !v.is_null_or_undefined() {
                                        log_str = truncate_chars(
                                            &v.to_string(ctx)?.to_std_string_lossy(),
                                            4096,
                                        );
                                    }
                                }
                                if let Ok(v) = obj.get(js_string!("updateUrl"), ctx) {
                                    if !v.is_null_or_undefined() {
                                        update_url = truncate_chars(
                                            &v.to_string(ctx)?.to_std_string_lossy(),
                                            2048,
                                        );
                                    }
                                }
                            }
                            let mut guard = st.borrow_mut();
                            guard.update_alert = Some(MusicUpdateAlert {
                                log: log_str,
                                update_url,
                            });
                            if guard.alert_deadline.is_none() {
                                guard.alert_deadline =
                                    Some(Instant::now() + Duration::from_millis(1500));
                            }
                        }
                        _ => {}
                    }
                    Ok(JsValue::undefined())
                })
            };
            register_native(&mut self.engine, "__gh_sendEvent", 2, f)?;
        }

        // 13. __gh_aes(data, mode, key, iv)
        {
            let st = Rc::clone(&self.state);
            let f = unsafe {
                NativeFunction::from_closure(move |_this, args, ctx| {
                    ensure_not_interrupted(&st)?;
                    let data = js_value_to_bytes(args.get_or_undefined(0), ctx)?;
                    let mode = args.get_or_undefined(1).to_string(ctx)?.to_std_string_lossy();
                    let key = js_value_to_bytes(args.get_or_undefined(2), ctx)?;
                    let iv_val = args.get_or_undefined(3);
                    let iv = if iv_val.is_null_or_undefined() {
                        None
                    } else {
                        Some(js_value_to_bytes(iv_val, ctx)?)
                    };
                    let out = aes_encrypt(&data, &mode, &key, iv.as_deref())
                        .map_err(|e| JsNativeError::typ().with_message(e))?;
                    Ok(JsUint8Array::from_iter(out, ctx)?.into())
                })
            };
            register_native(&mut self.engine, "__gh_aes", 4, f)?;
        }

        // 14. __gh_rsa(data, key, padding?)
        {
            let st = Rc::clone(&self.state);
            let f = unsafe {
                NativeFunction::from_closure(move |_this, args, ctx| {
                    ensure_not_interrupted(&st)?;
                    let data = js_value_to_bytes(args.get_or_undefined(0), ctx)?;
                    let key = args.get_or_undefined(1).to_string(ctx)?.to_std_string_lossy();
                    // 官方 LX Music 与 Go 1.0 默认采用 RSA_NO_PADDING（零填充到模长）；仅显式指定 pkcs1 时启用 PKCS#1 v1.5。
                    let no_padding = if args.get_or_undefined(2).is_null_or_undefined() {
                        true
                    } else {
                        let pad_arg = args.get_or_undefined(2);
                        if let Some(b) = pad_arg.as_boolean() {
                            !b
                        } else {
                            let s = pad_arg.to_string(ctx)?.to_std_string_lossy().to_ascii_lowercase();
                            !matches!(s.as_str(), "pkcs1" | "pkcs1_padding" | "1")
                        }
                    };
                    let out = rsa_public_encrypt(&data, &key, no_padding)
                        .map_err(|e| JsNativeError::typ().with_message(e))?;
                    Ok(JsUint8Array::from_iter(out, ctx)?.into())
                })
            };
            register_native(&mut self.engine, "__gh_rsa", 3, f)?;
        }

        // 15. __gh_md5(data)
        {
            let st = Rc::clone(&self.state);
            let f = unsafe {
                NativeFunction::from_closure(move |_this, args, ctx| {
                    ensure_not_interrupted(&st)?;
                    let data = js_value_to_bytes(args.get_or_undefined(0), ctx)?;
                    Ok(js_string!(md5_hex(&data)).into())
                })
            };
            register_native(&mut self.engine, "__gh_md5", 1, f)?;
        }

        // 16. __gh_sha256(data)
        {
            let st = Rc::clone(&self.state);
            let f = unsafe {
                NativeFunction::from_closure(move |_this, args, ctx| {
                    ensure_not_interrupted(&st)?;
                    let data = js_value_to_bytes(args.get_or_undefined(0), ctx)?;
                    Ok(js_string!(sha256_hex_bytes(&data)).into())
                })
            };
            register_native(&mut self.engine, "__gh_sha256", 1, f)?;
        }

        // 17. __gh_random(size)
        {
            let st = Rc::clone(&self.state);
            let f = unsafe {
                NativeFunction::from_closure(move |_this, args, ctx| {
                    ensure_not_interrupted(&st)?;
                    let raw = args.get_or_undefined(0).to_number(ctx).unwrap_or(16.0);
                    if !raw.is_finite() || raw < 0.0 || raw as usize > MAX_SANDBOX_BUFFER_BYTES {
                        return Err(JsNativeError::range()
                            .with_message("invalid randomBytes size")
                            .into());
                    }
                    let mut out = vec![0u8; raw as usize];
                    rand::thread_rng().fill_bytes(&mut out);
                    Ok(JsUint8Array::from_iter(out, ctx)?.into())
                })
            };
            register_native(&mut self.engine, "__gh_random", 1, f)?;
        }

        // 18. __gh_zlib(data, deflate)
        {
            let st = Rc::clone(&self.state);
            let f = unsafe {
                NativeFunction::from_closure(move |_this, args, ctx| {
                    ensure_not_interrupted(&st)?;
                    let data = js_value_to_bytes(args.get_or_undefined(0), ctx)?;
                    let deflate = args.get_or_undefined(1).to_boolean();
                    let out = if deflate {
                        zlib_deflate(&data)
                    } else {
                        zlib_inflate(&data)
                    }
                    .map_err(|e| JsNativeError::typ().with_message(e))?;
                    Ok(JsUint8Array::from_iter(out, ctx)?.into())
                })
            };
            register_native(&mut self.engine, "__gh_zlib", 2, f)?;
        }

        let trampoline_val = self
            .engine
            .eval(Source::from_bytes(LX_POLYFILL_JS))
            .map_err(|e| map_boa_error(&e, &mut self.engine))?;
        let trampoline = trampoline_val
            .as_object()
            .ok_or_else(|| JsHostError::Runtime("failed to initialize LX polyfill".into()))?;
        self.trampoline = Some(trampoline);
        Ok(())
    }

    /// 执行一段完整 LX JS 脚本正文并排空初始化事件循环（支持异步 `lx.request` 与定时器）。
    pub fn eval_script(
        &mut self,
        script: &str,
        http_bridge: Option<HostHttpBridge<'_>>,
    ) -> Result<Value, JsHostError> {
        let mut simple_bridge = http_bridge;
        let mut ext_storage = |req: &PendingHttpRequest| -> Result<VmHttpResponse, String> {
            let bridge = simple_bridge
                .as_deref_mut()
                .ok_or_else(|| "network bridge disabled during static init".to_owned())?;
            bridge(&req.url, &req.method, &req.headers, req.body.as_deref())
        };
        self.eval_script_ext(script, Some(&mut ext_storage))
    }

    /// 使用带扩展选项（重定向上限/单请求超时）的网络桥接执行脚本初始化。
    fn eval_script_ext(
        &mut self,
        script: &str,
        mut bridge: Option<ExtendedHttpBridge<'_>>,
    ) -> Result<Value, JsHostError> {
        self.check_budget()?;
        self.install_lx_environment(script)?;
        let cleaned = script.strip_prefix('\u{feff}').unwrap_or(script);
        let result = (|| {
            let eval_val = self
                .engine
                .eval(Source::from_bytes(cleaned))
                .map_err(|e| map_boa_error(&e, &mut self.engine))?;
            self.engine
                .run_jobs()
                .map_err(|e| map_boa_error(&e, &mut self.engine))?;
            self.drive_event_loop(None, true, &mut bridge)?;
            if let Some(init_err) = self.state.borrow().init_error.clone() {
                return Err(JsHostError::Runtime(init_err));
            }
            let json_val = eval_val
                .to_json(&mut self.engine)
                .ok()
                .flatten()
                .unwrap_or(Value::Null);
            Ok(json_val)
        })();
        self.cleanup_event_loop();
        result
    }

    /// 调用脚本通过 `lx.on(EVENT_NAMES.request, fn)` 注册的动态请求处理器并返回解析后的 JSON 结果。
    pub fn invoke_registered_request(
        &mut self,
        req: &LxUrlRequest,
        http_bridge: Option<HostHttpBridge<'_>>,
    ) -> Result<Value, JsHostError> {
        let mut simple_bridge = http_bridge;
        let mut ext_storage = |http_req: &PendingHttpRequest| -> Result<VmHttpResponse, String> {
            let bridge = simple_bridge
                .as_deref_mut()
                .ok_or_else(|| "network bridge disabled".to_owned())?;
            bridge(
                &http_req.url,
                &http_req.method,
                &http_req.headers,
                http_req.body.as_deref(),
            )
        };
        self.invoke_registered_request_ext(req, Some(&mut ext_storage))
    }

    /// 使用扩展网络桥接执行已注册的 `lx.on('request', ...)` 处理器并等待 Promise 落定。
    fn invoke_registered_request_ext(
        &mut self,
        req: &LxUrlRequest,
        mut bridge: Option<ExtendedHttpBridge<'_>>,
    ) -> Result<Value, JsHostError> {
        self.check_budget()?;
        if !self.has_request_handler() {
            return Err(JsHostError::Runtime(
                "script did not register lx.on('request', handler)".into(),
            ));
        }
        let Some(trampoline) = self.trampoline.clone() else {
            return Err(JsHostError::Runtime("LX runtime not initialized".into()));
        };

        let info = if req.action == "musicSearch" {
            req.music_info.clone()
        } else {
            json!({
                "type": req.quality,
                "musicInfo": req.music_info,
            })
        };
        let payload = json!({
            "source": req.platform,
            "action": req.action,
            "info": info,
        });

        let result = (|| {
            let payload_js = JsValue::from_json(&payload, &mut self.engine)
                .map_err(|e| map_boa_error(&e, &mut self.engine))?;
            let invoke_val = trampoline
                .get(js_string!("invokeRequest"), &mut self.engine)
                .map_err(|e| map_boa_error(&e, &mut self.engine))?;
            let invoke_fn = invoke_val
                .as_object()
                .and_then(|o| JsFunction::from_object(o.clone()))
                .ok_or_else(|| JsHostError::Runtime("missing invokeRequest trampoline".into()))?;

            let ret = invoke_fn
                .call(&JsValue::undefined(), &[payload_js], &mut self.engine)
                .map_err(|e| map_boa_error(&e, &mut self.engine))?;
            self.engine
                .run_jobs()
                .map_err(|e| map_boa_error(&e, &mut self.engine))?;

            let promise = ret
                .as_object()
                .and_then(|o| JsPromise::from_object(o.clone()).ok())
                .ok_or_else(|| JsHostError::Runtime("request trampoline did not return Promise".into()))?;

            self.drive_event_loop(Some(&promise), false, &mut bridge)?;

            match promise.state() {
                PromiseState::Fulfilled(val) => {
                    let stringify_val = trampoline
                        .get(js_string!("stringify"), &mut self.engine)
                        .map_err(|e| map_boa_error(&e, &mut self.engine))?;
                    let stringify_fn = stringify_val
                        .as_object()
                        .and_then(|o| JsFunction::from_object(o.clone()))
                        .ok_or_else(|| JsHostError::Runtime("missing stringify trampoline".into()))?;
                    let encoded = stringify_fn
                        .call(&JsValue::undefined(), &[val], &mut self.engine)
                        .map_err(|e| map_boa_error(&e, &mut self.engine))?;
                    if encoded.is_undefined() {
                        return Err(JsHostError::Runtime("source returned no result".into()));
                    }
                    let raw = encoded
                        .to_string(&mut self.engine)
                        .map_err(|e| map_boa_error(&e, &mut self.engine))?
                        .to_std_string_lossy();
                    if raw.len() > MAX_SANDBOX_BUFFER_BYTES {
                        return Err(JsHostError::Runtime("script result exceeds 2 MiB".into()));
                    }
                    serde_json::from_str::<Value>(&raw)
                        .map_err(|e| JsHostError::Runtime(format!("invalid JSON result: {e}")))
                }
                PromiseState::Rejected(reason) => {
                    let msg = reason
                        .to_string(&mut self.engine)
                        .map(|s| s.to_std_string_lossy())
                        .unwrap_or_else(|_| "promise rejected".into());
                    Err(JsHostError::Runtime(truncate_chars(&msg, 2048)))
                }
                PromiseState::Pending => {
                    Err(JsHostError::Runtime("request handler promise never settled".into()))
                }
            }
        })();
        self.cleanup_event_loop();
        result
    }

    /// 统一事件循环：交替执行微任务（`run_jobs`）、待发 HTTP 回调与到期定时器，严格受墙钟与中断控制。
    fn drive_event_loop(
        &mut self,
        pending_promise: Option<&JsPromise>,
        initializing: bool,
        bridge: &mut Option<ExtendedHttpBridge<'_>>,
    ) -> Result<(), JsHostError> {
        let Some(trampoline) = self.trampoline.clone() else {
            return Ok(());
        };

        loop {
            self.check_budget()?;
            self.engine
                .run_jobs()
                .map_err(|e| map_boa_error(&e, &mut self.engine))?;

            if let Some(promise) = pending_promise {
                if !matches!(promise.state(), PromiseState::Pending) {
                    return Ok(());
                }
            }

            if initializing {
                let st = self.state.borrow();
                if st.init_error.is_some() {
                    return Ok(());
                }
                if !st.inited_sources.is_empty() && st.has_request_handler {
                    return Ok(());
                }
                if let Some(alert_dl) = st.alert_deadline {
                    if st.inited_sources.is_empty() && Instant::now() >= alert_dl {
                        return Ok(());
                    }
                }
            }

            // 1. 优先派发一条待执行 HTTP 请求。
            let next_http = {
                let mut st = self.state.borrow_mut();
                st.pending_http.pop_front()
            };
            if let Some(http_req) = next_http {
                let outcome = if http_req.cancelled {
                    Err("request cancelled".to_owned())
                } else if let Some(cb) = bridge.as_deref_mut() {
                    cb(&http_req)
                } else {
                    Err("network bridge disabled during static init".to_owned())
                };
                self.check_budget()?;
                self.deliver_http_response(&trampoline, http_req.id, &http_req.url, outcome)?;
                continue;
            }

            // 2. 清理已取消定时器并检查最早到期定时器。
            let now = Instant::now();
            let next_due = {
                let mut st = self.state.borrow_mut();
                st.timers.retain(|t| !t.cancelled);
                st.timers
                    .iter()
                    .enumerate()
                    .min_by_key(|(_, t)| t.due_at)
                    .map(|(idx, t)| (idx, t.id, t.due_at))
            };

            let Some((idx, timer_id, due_at)) = next_due else {
                // 无待发 HTTP 且无活跃定时器：初始化或同步阶段可结束。
                if initializing {
                    let alert_dl = self.state.borrow().alert_deadline;
                    if let Some(dl) = alert_dl {
                        if self.state.borrow().inited_sources.is_empty() && now < dl {
                            let sleep_for = (dl - now)
                                .min(self.deadline.saturating_duration_since(now))
                                .min(Duration::from_millis(20));
                            if !sleep_for.is_zero() {
                                std::thread::sleep(sleep_for);
                                continue;
                            }
                        }
                    }
                }
                return Ok(());
            };

            if due_at <= now {
                let is_last = {
                    let mut st = self.state.borrow_mut();
                    if let Some(entry) = st.timers.get_mut(idx) {
                        entry.fired_count = entry.fired_count.saturating_add(1);
                        if let Some(iv) = entry.interval_ms {
                            if entry.fired_count >= MAX_INTERVAL_FIRES {
                                entry.cancelled = true;
                                true
                            } else {
                                entry.due_at = Instant::now() + Duration::from_millis(iv);
                                false
                            }
                        } else {
                            entry.cancelled = true;
                            true
                        }
                    } else {
                        true
                    }
                };
                self.deliver_timer(&trampoline, timer_id, is_last)?;
                continue;
            }

            let wait = (due_at - now)
                .min(self.deadline.saturating_duration_since(now))
                .min(Duration::from_millis(15));
            if wait.is_zero() {
                return Err(JsHostError::Interrupted);
            }
            std::thread::sleep(wait);
        }
    }

    /// 通过私有跳板将 HTTP 结果回调给脚本中的 `lx.request` 回调。
    fn deliver_http_response(
        &mut self,
        trampoline: &JsObject,
        id: u64,
        req_url: &str,
        outcome: Result<VmHttpResponse, String>,
    ) -> Result<(), JsHostError> {
        let deliver_val = trampoline
            .get(js_string!("deliverHttp"), &mut self.engine)
            .map_err(|e| map_boa_error(&e, &mut self.engine))?;
        let deliver_fn = deliver_val
            .as_object()
            .and_then(|o| JsFunction::from_object(o.clone()))
            .ok_or_else(|| JsHostError::Runtime("missing deliverHttp trampoline".into()))?;

        let args = match outcome {
            Ok(resp) => {
                let status_msg = reqwest::StatusCode::from_u16(resp.status_code)
                    .ok()
                    .and_then(|c| c.canonical_reason())
                    .unwrap_or_default();
                let raw_bytes = if !resp.body_bytes.is_empty() {
                    resp.body_bytes
                } else if !resp.body.is_null() {
                    match &resp.body {
                        Value::String(s) => s.as_bytes().to_vec(),
                        other => serde_json::to_vec(other).unwrap_or_default(),
                    }
                } else {
                    Vec::new()
                };
                let headers_lower: BTreeMap<String, String> = resp
                    .headers
                    .into_iter()
                    .map(|(k, v)| (k.to_ascii_lowercase(), v))
                    .collect();
                let meta_json = json!({
                    "statusCode": resp.status_code,
                    "statusMessage": status_msg,
                    "headers": headers_lower,
                    "bytes": raw_bytes.len(),
                    "body": resp.body,
                    "url": req_url,
                });
                let meta_js = JsValue::from_json(&meta_json, &mut self.engine)
                    .map_err(|e| map_boa_error(&e, &mut self.engine))?;
                let raw_js: JsValue = JsUint8Array::from_iter(raw_bytes, &mut self.engine)
                    .map_err(|e| map_boa_error(&e, &mut self.engine))?
                    .into();
                vec![JsValue::new(id as f64), JsValue::null(), meta_js, raw_js]
            }
            Err(err_msg) => {
                vec![
                    JsValue::new(id as f64),
                    js_string!(err_msg).into(),
                    JsValue::null(),
                    JsValue::null(),
                ]
            }
        };

        deliver_fn
            .call(&JsValue::undefined(), &args, &mut self.engine)
            .map_err(|e| map_boa_error(&e, &mut self.engine))?;
        self.engine
            .run_jobs()
            .map_err(|e| map_boa_error(&e, &mut self.engine))?;
        Ok(())
    }

    /// 通过私有跳板触发到期定时器回调。
    fn deliver_timer(
        &mut self,
        trampoline: &JsObject,
        id: u64,
        is_last: bool,
    ) -> Result<(), JsHostError> {
        let deliver_val = trampoline
            .get(js_string!("deliverTimer"), &mut self.engine)
            .map_err(|e| map_boa_error(&e, &mut self.engine))?;
        let deliver_fn = deliver_val
            .as_object()
            .and_then(|o| JsFunction::from_object(o.clone()))
            .ok_or_else(|| JsHostError::Runtime("missing deliverTimer trampoline".into()))?;
        if let Err(err) = deliver_fn.call(
            &JsValue::undefined(),
            &[JsValue::new(id as f64), JsValue::new(is_last)],
            &mut self.engine,
        ) {
            if err.as_native().is_some_and(JsNativeError::is_runtime_limit) {
                return Err(JsHostError::Interrupted);
            }
            let msg = format_boa_error(&err, &mut self.engine);
            let mut st = self.state.borrow_mut();
            if st.console.len() < MAX_CONSOLE_LINES {
                st.console
                    .push(truncate_chars(&format!("timer callback: {msg}"), 1024));
            }
        }
        self.engine
            .run_jobs()
            .map_err(|e| map_boa_error(&e, &mut self.engine))?;
        Ok(())
    }
}

/// 在异步 Tokio 环境中运行 Boa 沙箱执行 LX 脚本的 `lx.on('request', ...)` 动态处理函数（使用默认环境）。
pub async fn run_dynamic_lx_request(
    script: &str,
    req: &LxUrlRequest,
    policy: &ScriptNetworkPolicy,
    limits: &JsExecutionLimits,
    interrupted: Arc<AtomicBool>,
) -> Result<Value, JsHostError> {
    run_dynamic_lx_request_with_env(
        script,
        req,
        policy,
        limits,
        interrupted,
        default_lx_environment(),
    )
    .await
}

/// 在异步 Tokio 环境中以指定 `lx.env` 运行 Boa 沙箱执行 LX 脚本动态请求处理器。
pub async fn run_dynamic_lx_request_with_env(
    script: &str,
    req: &LxUrlRequest,
    policy: &ScriptNetworkPolicy,
    limits: &JsExecutionLimits,
    interrupted: Arc<AtomicBool>,
    environment: &str,
) -> Result<Value, JsHostError> {
    let (_, value) = run_lx_worker(script, Some(req), policy, limits, interrupted, environment).await?;
    Ok(value)
}

/// 在异步 Tokio 环境中运行 Boa 沙箱初始化 LX 音源脚本（使用默认环境）。
pub async fn init_dynamic_lx_source(
    script: &str,
    policy: &ScriptNetworkPolicy,
    limits: &JsExecutionLimits,
) -> Result<LxInitReport, JsHostError> {
    init_dynamic_lx_source_with_env(script, policy, limits, default_lx_environment()).await
}

/// 在异步 Tokio 环境中以指定 `lx.env` 运行 Boa 沙箱初始化 LX 音源脚本。
pub async fn init_dynamic_lx_source_with_env(
    script: &str,
    policy: &ScriptNetworkPolicy,
    limits: &JsExecutionLimits,
    environment: &str,
) -> Result<LxInitReport, JsHostError> {
    let (report, _) =
        run_lx_worker(script, None, policy, limits, Default::default(), environment).await?;
    Ok(report)
}

/// 在独立阻塞工作线程中驱动 Boa 沙箱与受限 HTTP 网络策略，支持超时自动中断与资源回收。
async fn run_lx_worker(
    script: &str,
    req: Option<&LxUrlRequest>,
    policy: &ScriptNetworkPolicy,
    limits: &JsExecutionLimits,
    interrupted: Arc<AtomicBool>,
    environment: &str,
) -> Result<(LxInitReport, Value), JsHostError> {
    if script.len() > limits.max_script_bytes {
        return Err(JsHostError::ScriptTooLarge {
            actual: script.len(),
            limit: limits.max_script_bytes,
        });
    }
    if script.trim().is_empty() {
        return Err(JsHostError::Runtime("empty script".into()));
    }

    struct CancelVm(Option<Arc<AtomicBool>>);
    impl Drop for CancelVm {
        fn drop(&mut self) {
            if let Some(stop) = &self.0 {
                stop.store(true, Ordering::Release);
            }
        }
    }
    let mut cancel = CancelVm(Some(Arc::clone(&interrupted)));
    let budget = Duration::from_millis(
        if req.is_some() {
            limits.call_timeout_ms
        } else {
            limits.init_timeout_ms
        }
        .max(100),
    );
    let script_owned = script.to_owned();
    let req_owned = req.cloned();
    let policy_owned = policy.clone();
    let limits_owned = limits.clone();
    let env_owned = normalize_lx_environment(environment).to_owned();
    let handle = tokio::runtime::Handle::current();

    let worker = tokio::task::spawn_blocking(move || {
        let started = Instant::now();
        let vm_deadline = started + budget.min(Duration::from_secs(30));
        let mut vm = JsVmContext::new_with_env(&limits_owned, Arc::clone(&interrupted), &env_owned);
        vm.set_deadline(vm_deadline);

        let mut bridge = |http_req: &PendingHttpRequest| -> Result<VmHttpResponse, String> {
            let method = reqwest::Method::from_bytes(http_req.method.as_bytes())
                .map_err(|_| "invalid HTTP method".to_owned())?;
            let url = http_req.url.clone();
            let hdrs = http_req.headers.clone();
            let body_vec = http_req.body.clone();
            let mut pol = policy_owned.clone();
            pol.max_response_bytes = pol
                .max_response_bytes
                .min(limits_owned.max_http_response_bytes);
            if let Some(max_redir) = http_req.max_redirects {
                pol.max_redirects = max_redir.min(8);
            }
            let req_timeout = http_req
                .timeout_ms
                .unwrap_or(limits_owned.http_request_timeout_ms)
                .clamp(1_000, limits_owned.http_request_timeout_ms.max(1_000));
            pol.timeout_ms = pol.timeout_ms.min(req_timeout);

            let stop = Arc::clone(&interrupted);
            handle.block_on(async move {
                let request = pol.fetch_bytes(method, &url, &hdrs, body_vec);
                tokio::pin!(request);
                let (status, resp_hdrs, resp_bytes) = loop {
                    if stop.load(Ordering::Acquire) || Instant::now() >= vm_deadline {
                        return Err("interrupted".into());
                    }
                    if let Ok(result) =
                        tokio::time::timeout(Duration::from_millis(50), &mut request).await
                    {
                        break result.map_err(|e| e.to_string())?;
                    }
                };
                let parsed_body = serde_json::from_slice::<Value>(
                    resp_bytes
                        .strip_prefix(&[0xef, 0xbb, 0xbf])
                        .unwrap_or(&resp_bytes),
                )
                .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&resp_bytes).into_owned()));
                let mut hmap = BTreeMap::new();
                for (k, v) in resp_hdrs.iter() {
                    if let Ok(val) = v.to_str() {
                        hmap.entry(k.as_str().to_ascii_lowercase())
                            .and_modify(|prev: &mut String| {
                                prev.push_str(", ");
                                prev.push_str(val);
                            })
                            .or_insert_with(|| val.to_owned());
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

        vm.eval_script_ext(&script_owned, Some(&mut bridge))?;
        let init_ms = started.elapsed().as_millis() as i64;
        let has_handler = vm.has_request_handler();
        let value = match req_owned {
            Some(ref r) => vm.invoke_registered_request_ext(r, Some(&mut bridge))?,
            None => Value::Null,
        };
        Ok((
            LxInitReport {
                init_ms,
                metadata: parse_lx_header_metadata(&script_owned),
                sources: vm.inited_sources,
                update_alert: vm.update_alert,
                has_handler,
                console: vm.console,
            },
            value,
        ))
    });

    let result = tokio::time::timeout(budget, worker)
        .await
        .map_err(|_| JsHostError::Interrupted)?;
    cancel.0.take();
    result.map_err(|_| JsHostError::Runtime("js vm worker failed".into()))?
}

/// 在每个原生桥接回调入口检查是否已超时或被外部中断。
fn ensure_not_interrupted(state: &Rc<RefCell<SharedHostState>>) -> JsResult<()> {
    let guard = state.borrow();
    if guard.interrupted.load(Ordering::Acquire) || Instant::now() >= guard.deadline {
        return Err(JsNativeError::runtime_limit()
            .with_message("script execution interrupted or timed out")
            .into());
    }
    Ok(())
}

/// 将 Boa `JsError` 映射为统一的 `JsHostError`（严格区分 `RuntimeLimit` 中断与脚本异常）。
fn map_boa_error(err: &JsError, ctx: &mut Context) -> JsHostError {
    if err.as_native().is_some_and(JsNativeError::is_runtime_limit) {
        return JsHostError::Interrupted;
    }
    JsHostError::Runtime(truncate_chars(&format_boa_error(err, ctx), 2048))
}

/// 将 Boa `JsError` 格式化为可读错误消息。
fn format_boa_error(err: &JsError, ctx: &mut Context) -> String {
    if let Ok(native) = err.try_native(ctx) {
        let msg = native.message();
        if !msg.is_empty() {
            return msg.to_owned();
        }
    }
    err.to_string()
}

/// 将任意 JS 值（`Uint8Array`/`Buffer`/任意 `TypedArray`/`ArrayBuffer`/数字数组/字符串）安全转换为字节数组。
fn js_value_to_bytes(val: &JsValue, ctx: &mut Context) -> JsResult<Vec<u8>> {
    if val.is_null_or_undefined() {
        return Ok(Vec::new());
    }
    if val.is_string() {
        let bytes = val.to_string(ctx)?.to_std_string_lossy().into_bytes();
        if bytes.len() > MAX_SANDBOX_BUFFER_BYTES {
            return Err(JsNativeError::range().with_message("Buffer too large").into());
        }
        return Ok(bytes);
    }
    if let Some(obj) = val.as_object() {
        if let Ok(ta) = JsTypedArray::from_object(obj.clone()) {
            let offset = ta.byte_offset(ctx)?;
            let len = ta.byte_length(ctx)?;
            if len > MAX_SANDBOX_BUFFER_BYTES {
                return Err(JsNativeError::range().with_message("Buffer too large").into());
            }
            let buf_val = ta.buffer(ctx)?;
            if let Some(buf_obj) = buf_val.as_object() {
                if let Ok(ab) = JsArrayBuffer::from_object(buf_obj.clone()) {
                    let data = ab.data().ok_or_else(|| {
                        JsNativeError::typ().with_message("ArrayBuffer is detached")
                    })?;
                    let end = offset.saturating_add(len).min(data.len());
                    return Ok(data[offset.min(end)..end].to_vec());
                }
            }
        }
        if let Ok(ab) = JsArrayBuffer::from_object(obj.clone()) {
            let data = ab
                .data()
                .ok_or_else(|| JsNativeError::typ().with_message("ArrayBuffer is detached"))?;
            if data.len() > MAX_SANDBOX_BUFFER_BYTES {
                return Err(JsNativeError::range().with_message("Buffer too large").into());
            }
            return Ok(data.to_vec());
        }
        if let Ok(arr) = JsArray::from_object(obj.clone()) {
            let len = arr.length(ctx)? as usize;
            if len > MAX_SANDBOX_BUFFER_BYTES {
                return Err(JsNativeError::range().with_message("Buffer too large").into());
            }
            let mut out = Vec::with_capacity(len);
            for i in 0..len {
                let n = arr.get(i, ctx)?.to_number(ctx).unwrap_or(0.0);
                out.push((n as i64 & 0xff) as u8);
            }
            return Ok(out);
        }
    }
    let bytes = val.to_string(ctx)?.to_std_string_lossy().into_bytes();
    if bytes.len() > MAX_SANDBOX_BUFFER_BYTES {
        return Err(JsNativeError::range().with_message("Buffer too large").into());
    }
    Ok(bytes)
}

/// 解析 `lx.send('inited', { sources })` 中的平台能力表并过滤未知动作/音质别名（对齐 Go 1.0 `readCaps`）。
fn parse_inited_sources(
    data: &JsValue,
    ctx: &mut Context,
) -> Result<BTreeMap<String, MusicPlatformCaps>, String> {
    let obj = data
        .as_object()
        .ok_or_else(|| "inited requires an options object".to_owned())?;
    let sources_val = obj
        .get(js_string!("sources"), ctx)
        .map_err(|e| format_boa_error(&e, ctx))?;
    let sources_json = sources_val
        .to_json(ctx)
        .map_err(|e| format_boa_error(&e, ctx))?
        .ok_or_else(|| "inited.sources is missing".to_owned())?;
    let sources_map = sources_json
        .as_object()
        .ok_or_else(|| "inited.sources must be an object".to_owned())?;
    if sources_map.len() > 32 {
        return Err("excessive platform declarations".into());
    }

    let mut out = BTreeMap::new();
    for (plat, entry) in sources_map {
        if plat.is_empty() || plat.len() > 40 || plat.chars().any(char::is_whitespace) {
            return Err("invalid platform declaration".into());
        }
        let Some(entry_obj) = entry.as_object() else {
            return Err(format!("invalid platform capabilities: {plat}"));
        };
        let mut actions = Vec::new();
        if let Some(arr) = entry_obj.get("actions").and_then(Value::as_array) {
            if arr.len() > 16 {
                return Err("excessive platform actions".into());
            }
            for item in arr {
                if let Some(a) = item.as_str() {
                    if matches!(a, "musicUrl" | "musicSearch" | "lyric" | "pic")
                        && !actions.iter().any(|existing| existing == a)
                    {
                        actions.push(a.to_owned());
                    }
                }
            }
        }
        let mut qualitys = Vec::new();
        if let Some(arr) = entry_obj.get("qualitys").and_then(Value::as_array) {
            if arr.len() > 20 {
                return Err("excessive platform qualities".into());
            }
            for item in arr {
                if let Some(q) = item.as_str() {
                    let trimmed = q.trim();
                    if is_supported_quality_alias(trimmed)
                        && !qualitys.iter().any(|existing| existing == trimmed)
                    {
                        qualitys.push(trimmed.to_owned());
                    }
                }
            }
        }
        if !actions.is_empty() {
            out.insert(plat.clone(), MusicPlatformCaps { actions, qualitys });
        }
    }
    if out.is_empty() {
        return Err("source declares no supported actions".into());
    }
    Ok(out)
}

struct ParsedHttpOptions {
    url: String,
    method: String,
    headers: Vec<(String, String)>,
    body: Option<Vec<u8>>,
    max_redirects: Option<usize>,
    timeout_ms: Option<u64>,
}

/// 解析 `lx.request(url, options, cb)` 的方法、请求头、表单/JSON/二进制正文、重定向与超时参数（对齐 Go 1.0 `buildRequest`）。
fn parse_http_request_options(
    url: &str,
    opts_val: &JsValue,
    binary_body: Option<Vec<u8>>,
    ctx: &mut Context,
) -> JsResult<ParsedHttpOptions> {
    let mut method = "GET".to_owned();
    let mut headers: Vec<(String, String)> = Vec::new();
    let mut body: Option<Vec<u8>> = None;
    let mut content_type: Option<String> = None;
    let mut max_redirects: Option<usize> = None;
    let mut timeout_ms: Option<u64> = None;

    if let Some(obj) = opts_val.as_object() {
        if let Ok(m_val) = obj.get(js_string!("method"), ctx) {
            if !m_val.is_null_or_undefined() {
                let m = m_val.to_string(ctx)?.to_std_string_lossy().trim().to_ascii_uppercase();
                if !m.is_empty() {
                    method = m;
                }
            }
        }
        if !matches!(
            method.as_str(),
            "GET" | "POST" | "PUT" | "DELETE" | "HEAD" | "PATCH" | "OPTIONS"
        ) {
            return Err(JsNativeError::typ()
                .with_message("HTTP method is blocked")
                .into());
        }

        if let Ok(h_val) = obj.get(js_string!("headers"), ctx) {
            if let Ok(Some(Value::Object(hmap))) = h_val.to_json(ctx) {
                for (k, v) in hmap {
                    if v.is_null() {
                        continue;
                    }
                    let lower = k.to_ascii_lowercase();
                    if lower.starts_with("proxy-")
                        || matches!(
                            lower.as_str(),
                            "host" | "accept-encoding" | "transfer-encoding" | "content-length" | "connection"
                        )
                    {
                        continue;
                    }
                    let val_str = match v {
                        Value::String(s) => s,
                        other => other.to_string(),
                    };
                    headers.push((k, val_str));
                }
            }
        }

        // Redirect controls: `redirect: 'manual'` or `follow_max: N`.
        if let Ok(r_val) = obj.get(js_string!("redirect"), ctx) {
            if !r_val.is_null_or_undefined()
                && r_val.to_string(ctx)?.to_std_string_lossy().eq_ignore_ascii_case("manual")
            {
                max_redirects = Some(0);
            }
        }
        if max_redirects.is_none() {
            if let Ok(f_val) = obj.get(js_string!("follow_max"), ctx) {
                if !f_val.is_null_or_undefined() {
                    let n = f_val.to_number(ctx).unwrap_or(8.0);
                    if n.is_finite() {
                        max_redirects = Some((n.max(0.0) as usize).min(8));
                    }
                }
            }
        }

        // Per-request timeout.
        if let Ok(t_val) = obj.get(js_string!("timeout"), ctx) {
            if !t_val.is_null_or_undefined() {
                let n = t_val.to_number(ctx).unwrap_or(0.0);
                if n.is_finite() && n > 0.0 {
                    timeout_ms = Some((n as u64).clamp(1_000, 30_000));
                }
            }
        }

        // Body precedence matches Go 1.0: `form` > `formData` > `binary_body` > `body`.
        let form_val = obj.get(js_string!("form"), ctx).unwrap_or_default();
        let form_data_val = obj.get(js_string!("formData"), ctx).unwrap_or_default();
        if !form_val.is_null_or_undefined() {
            if let Ok(Some(Value::Object(fields))) = form_val.to_json(ctx) {
                let mut pairs = url::form_urlencoded::Serializer::new(String::new());
                for (k, v) in fields {
                    let s = match v {
                        Value::String(s) => s,
                        Value::Null => String::new(),
                        other => other.to_string(),
                    };
                    pairs.append_pair(&k, &s);
                }
                body = Some(pairs.finish().into_bytes());
                content_type = Some("application/x-www-form-urlencoded".to_owned());
            }
        } else if !form_data_val.is_null_or_undefined() {
            if let Ok(Some(Value::Object(fields))) = form_data_val.to_json(ctx) {
                let boundary = format!("----GhostHandBoundary{}", rand::random::<u64>());
                let mut raw = Vec::new();
                for (k, v) in fields {
                    let s = match v {
                        Value::String(s) => s,
                        Value::Null => String::new(),
                        other => other.to_string(),
                    };
                    let safe_k = k.replace(['"', '\r', '\n'], "_");
                    raw.extend_from_slice(
                        format!(
                            "--{boundary}\r\nContent-Disposition: form-data; name=\"{safe_k}\"\r\n\r\n{s}\r\n"
                        )
                        .as_bytes(),
                    );
                }
                raw.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
                body = Some(raw);
                content_type = Some(format!("multipart/form-data; boundary={boundary}"));
            }
        } else if let Some(bin) = binary_body {
            body = Some(bin);
        } else {
            let body_val = obj.get(js_string!("body"), ctx).unwrap_or_default();
            if !body_val.is_null_or_undefined() {
                if body_val.is_string() {
                    body = Some(body_val.to_string(ctx)?.to_std_string_lossy().into_bytes());
                } else if let Ok(Some(json_val)) = body_val.to_json(ctx) {
                    body = Some(json_val.to_string().into_bytes());
                    content_type = Some("application/json".to_owned());
                }
            }
        }
    }

    if body.as_ref().is_some_and(|b| b.len() > MAX_SANDBOX_BUFFER_BYTES) {
        return Err(JsNativeError::range()
            .with_message("HTTP request exceeds 2 MiB")
            .into());
    }
    if let Some(ct) = content_type {
        if !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("content-type")) {
            headers.push(("Content-Type".into(), ct));
        }
    }
    if !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("user-agent")) {
        headers.push(("User-Agent".into(), DEFAULT_BROWSER_UA.into()));
    }

    Ok(ParsedHttpOptions {
        url: url.to_owned(),
        method,
        headers,
        body,
        max_redirects,
        timeout_ms,
    })
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_owned();
    }
    s.chars().take(max_chars).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::{JsHostEngine, SandboxJsHost};
    use base64::engine::general_purpose::STANDARD as BASE64_STD;
    use base64::Engine as _;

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
            globalThis.order = [];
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

        let order = vm.eval_global_json("globalThis.order").expect("order");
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
    fn obfuscated_es6_script_aes_regex_and_function_props_work() {
        // 模拟真实混淆洛雪音源：字符串数组旋转、函数对象挂属性、正则、位运算、Map、console.groupEnd、忽略未知 lx.on 事件与未知音质别名。
        let script = r#"
            function _0xdec(i) {
                if (!_0xdec.cache) _0xdec.cache = new Map();
                const arr = ['wy', 'musicUrl', 'flac', 'jyeffect', '128k'];
                return arr[i];
            }
            console.group('obf');
            console.groupEnd();
            const key = Buffer.from('0123456789abcdef', 'utf8');
            const enc = lx.utils.crypto.aesEncrypt(Buffer.from('hello'), 'aes-128-ecb', key);
            const okAes = enc.toString('hex').length === 32;
            const cleaned = 'wy_123'.replace(/^([a-z]+)_(\d+)$/i, '$1:$2');
            lx.on('unsupportedEvent', () => {});
            lx.on(lx.EVENT_NAMES.request, async ({ source, info }) => {
                return 'https://cdn.example.com/' + cleaned + '/' + (okAes ? info.type : 'bad');
            });
            lx.send(lx.EVENT_NAMES.inited, {
                sources: {
                    [_0xdec(0)]: {
                        actions: [_0xdec(1)],
                        qualitys: [_0xdec(4), _0xdec(2), _0xdec(3)],
                    }
                }
            });
        "#;
        let limits = JsExecutionLimits::default();
        let mut vm = JsVmContext::new_with_env(&limits, Arc::new(AtomicBool::new(false)), "mobile");
        vm.eval_script(script, None).expect("obfuscated init ok");
        assert!(vm.has_request_handler());
        let wy = vm.inited_sources.get("wy").expect("wy caps");
        assert_eq!(wy.qualitys, vec!["128k", "flac"]); // 未知别名 jyeffect 被安全过滤
        assert_eq!(
            vm.eval_global_json("lx.env"),
            Some(Value::String("mobile".into()))
        );
        let req = LxUrlRequest {
            platform: "wy".into(),
            action: "musicUrl".into(),
            quality: "flac".into(),
            music_info: json!({ "id": "123" }),
        };
        let out = vm.invoke_registered_request(&req, None).expect("invoke ok");
        assert_eq!(out.as_str(), Some("https://cdn.example.com/wy:123/flac"));
    }

    #[test]
    fn fetch_url_search_params_csprng_and_rsa_encrypt_work() {
        let mut n = vec![0x00u8, 0xc3u8];
        n.extend_from_slice(&[0x5au8; 30]);
        n.push(0x01u8);
        let e = vec![0x01u8, 0x00u8, 0x01u8];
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
        assert_eq!(res["cipherLen"], 64);
        assert!(fetched_url.contains("br=320"));
    }

    #[test]
    fn real_obfuscated_lx_sample_script_initializes_five_platforms() {
        let sample_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../示范文件/0 优质/洛雪音乐源 1.0.0 v2-fix.js");
        let Ok(script) = std::fs::read_to_string(&sample_path) else {
            return;
        };
        let limits = JsExecutionLimits::default();
        let mut vm = JsVmContext::new(&limits, Arc::new(AtomicBool::new(false)));
        vm.eval_script(&script, None)
            .expect("real obfuscated LX script must initialize cleanly");
        assert!(vm.has_request_handler());
        for plat in ["tx", "kg", "kw", "wy", "mg"] {
            assert!(
                vm.inited_sources.contains_key(plat),
                "expected platform `{plat}` in inited sources"
            );
        }
    }

    #[test]
    fn polyfill_buffer_text_codec_promise_any_and_header_extraction_work() {
        let script = r#"
            const { EVENT_NAMES, on, send } = globalThis.lx;
            const b1 = Buffer.alloc(4, 0x41);
            const b2 = Buffer.from('BC', 'utf8');
            const joined = Buffer.concat([b1, b2]);
            const enc = new TextEncoder().encode('音乐');
            const dec = new TextDecoder('utf-8').decode(enc);
            const hasOwnOk = Object.hasOwn({ a: 1 }, 'a') && !Object.hasOwn({}, 'toString');
            const atOk = [10, 20, 30].at(-1) === 30;
            send(EVENT_NAMES.inited, {
                sources: { wy: { actions: ['musicUrl'], qualitys: ['flac'] } }
            });
            on(EVENT_NAMES.request, async () => {
                const winner = await Promise.any([Promise.reject('fail'), Promise.resolve('https://cdn.example.com/a.flac')]);
                return {
                    url: winner,
                    headers: {
                        'Referer': 'https://music.163.com/',
                        'Host': 'evil.example.com',
                        'Proxy-Authorization': 'secret'
                    },
                    meta: {
                        isBuf: Buffer.isBuffer(joined),
                        str: joined.toString('utf8'),
                        dec,
                        hasOwnOk,
                        atOk
                    }
                };
            });
        "#;
        let limits = JsExecutionLimits::default();
        let mut vm = JsVmContext::new(&limits, Arc::new(AtomicBool::new(false)));
        vm.eval_script(script, None).expect("polyfill init ok");
        let req = LxUrlRequest {
            platform: "wy".into(),
            action: "musicUrl".into(),
            quality: "flac".into(),
            music_info: json!({ "id": "1" }),
        };
        let out = vm.invoke_registered_request(&req, None).expect("invoke ok");
        assert_eq!(out["url"], "https://cdn.example.com/a.flac");
        assert_eq!(out["meta"]["isBuf"], true);
        assert_eq!(out["meta"]["str"], "AAAABC");
        assert_eq!(out["meta"]["dec"], "音乐");
        assert_eq!(out["meta"]["hasOwnOk"], true);
        assert_eq!(out["meta"]["atOk"], true);
        let headers = crate::evaluator::extract_headers_from_json(&out);
        assert_eq!(
            headers,
            vec![("Referer".to_owned(), "https://music.163.com/".to_owned())]
        );
    }
}
