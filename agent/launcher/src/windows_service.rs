//! Bridge the Windows service lifecycle to the existing supervisor.

use std::fs::OpenOptions;
use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, Ordering};
use std::{io, ptr, sync::OnceLock};

use ghosthand_launcher::events::ServiceEvent;
use ghosthand_launcher::service::{read_op_intent, LauncherLayout};
use ghosthand_launcher::supervisor::{run_supervisor, SupervisorConfig};
use tokio::sync::{mpsc, watch};
use tracing_subscriber::EnvFilter;
use windows_sys::core::w;
use windows_sys::Win32::Foundation::{
    ERROR_CALL_NOT_IMPLEMENTED, ERROR_FAILED_SERVICE_CONTROLLER_CONNECT, NO_ERROR,
};
use windows_sys::Win32::System::Services::*;

// GhostHandSvc is the only service in this process. SCM invokes its callbacks
// on separate threads, which must not borrow the dispatcher's stack.
static SERVICE: OnceLock<SupervisorConfig> = OnceLock::new();
static EVENTS_TX: OnceLock<mpsc::Sender<ServiceEvent>> = OnceLock::new();
static STOP_TX: OnceLock<watch::Sender<bool>> = OnceLock::new();
static STOP_REQUESTED: AtomicBool = AtomicBool::new(false);
static STATUS_HANDLE: AtomicPtr<core::ffi::c_void> = AtomicPtr::new(ptr::null_mut());
static CURRENT_STATE: AtomicU32 = AtomicU32::new(SERVICE_START_PENDING);
static CURRENT_ACCEPTED: AtomicU32 = AtomicU32::new(0);

const CONFIG_FILE: &str = "ghosthand-service.json";
const WTS_CONSOLE_CONNECT: u32 = 1;
const WTS_CONSOLE_DISCONNECT: u32 = 2;
const WTS_REMOTE_CONNECT: u32 = 3;
const WTS_REMOTE_DISCONNECT: u32 = 4;
const WTS_SESSION_LOGON: u32 = 5;
const WTS_SESSION_LOGOFF: u32 = 6;
const WTS_SESSION_LOCK: u32 = 7;
const WTS_SESSION_UNLOCK: u32 = 8;

/// 将 Session 0 服务启动/控制异常追加记录到本地诊断日志，避免无控制台时丢失错误上下文。
fn log_service_diag(layout: &LauncherLayout, message: &str) {
    let dir = layout.root.join("logs");
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("launcher-service.log");
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(file, "[{}] {message}", gh_protocol::now_unix_ms());
    }
}

/// 将 SCM 会话与电源通知映射为传给 Core 的标准 `ServiceEvent`。
fn map_scm_event(control: u32, event_type: u32) -> Option<ServiceEvent> {
    match control {
        SERVICE_CONTROL_SESSIONCHANGE => {
            let kind = match event_type {
                WTS_CONSOLE_CONNECT => "console_connect",
                WTS_CONSOLE_DISCONNECT => "console_disconnect",
                WTS_REMOTE_CONNECT => "remote_connect",
                WTS_REMOTE_DISCONNECT => "remote_disconnect",
                WTS_SESSION_LOGON => "session_logon",
                WTS_SESSION_LOGOFF => "session_logoff",
                WTS_SESSION_LOCK => "session_lock",
                WTS_SESSION_UNLOCK => "session_unlock",
                _ => "session",
            };
            Some(ServiceEvent {
                kind: kind.to_owned(),
                code: event_type,
            })
        }
        SERVICE_CONTROL_POWEREVENT => Some(ServiceEvent::power_change(event_type)),
        _ => None,
    }
}

fn report_status(handle: SERVICE_STATUS_HANDLE, state: u32, accepted: u32, hint: u32) -> bool {
    CURRENT_STATE.store(state, Ordering::Release);
    CURRENT_ACCEPTED.store(accepted, Ordering::Release);
    let status = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: state,
        dwControlsAccepted: accepted,
        dwWaitHint: hint,
        dwCheckPoint: u32::from(hint != 0),
        ..Default::default()
    };
    // SAFETY: `handle` is the valid SCM status handle registered by `service_main`.
    unsafe { SetServiceStatus(handle, &status) != 0 }
}

pub fn remove_config(layout: &LauncherLayout) {
    if let Err(e) = std::fs::remove_file(layout.bootstrap.join(CONFIG_FILE)) {
        if e.kind() != io::ErrorKind::NotFound {
            tracing::warn!(error = %e, "could not remove service configuration");
        }
    }
}

pub fn dispatch(cfg: &SupervisorConfig) -> io::Result<bool> {
    SERVICE
        .set(cfg.clone())
        .map_err(|_| io::Error::other("service dispatcher already initialized"))?;
    // 使用可写 UTF-16 缓冲区，避免将只读 .rdata 常量强转为 *mut u16 传入 Win32 API。
    let mut svc_name: Vec<u16> = "GhostHandSvc\0".encode_utf16().collect();
    let table = [
        SERVICE_TABLE_ENTRYW {
            lpServiceName: svc_name.as_mut_ptr(),
            lpServiceProc: Some(service_main),
        },
        SERVICE_TABLE_ENTRYW {
            lpServiceName: ptr::null_mut(),
            lpServiceProc: None,
        },
    ];
    // SAFETY: the terminated table and writable service name buffer outlive this blocking call.
    if unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) } != 0 {
        return Ok(true);
    }
    let err = io::Error::last_os_error();
    if err.raw_os_error() == Some(ERROR_FAILED_SERVICE_CONTROLLER_CONNECT as i32) {
        Ok(false)
    } else {
        log_service_diag(&cfg.layout, &format!("StartServiceCtrlDispatcherW failed: {err}"));
        Err(err)
    }
}

/// 扩展 SCM 服务控制回调函数：处理停服、状态查询、交互会话切换与电源事件并转发给 Core。
unsafe extern "system" fn control_ex(
    code: u32,
    event_type: u32,
    _event_data: *mut core::ffi::c_void,
    _context: *mut core::ffi::c_void,
) -> u32 {
    match code {
        SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => {
            STOP_REQUESTED.store(true, Ordering::Release);
            let handle = STATUS_HANDLE.load(Ordering::Acquire);
            if !handle.is_null() {
                let _ = report_status(handle, SERVICE_STOP_PENDING, 0, 15_000);
            }
            if let Some(tx) = STOP_TX.get() {
                let _ = tx.send(true);
            }
            NO_ERROR
        }
        SERVICE_CONTROL_INTERROGATE => {
            let handle = STATUS_HANDLE.load(Ordering::Acquire);
            if !handle.is_null() {
                let state = CURRENT_STATE.load(Ordering::Acquire);
                let accepted = CURRENT_ACCEPTED.load(Ordering::Acquire);
                let _ = report_status(handle, state, accepted, 0);
            }
            NO_ERROR
        }
        SERVICE_CONTROL_SESSIONCHANGE | SERVICE_CONTROL_POWEREVENT => {
            if let Some(ev) = map_scm_event(code, event_type) {
                if let Some(tx) = EVENTS_TX.get() {
                    let _ = tx.try_send(ev);
                }
            }
            NO_ERROR
        }
        _ => ERROR_CALL_NOT_IMPLEMENTED,
    }
}

unsafe extern "system" fn service_main(argc: u32, argv: *mut *mut u16) {
    let Some(original) = SERVICE.get() else {
        return;
    };
    let name_ptr = if argc > 0 && !argv.is_null() {
        // SAFETY: SCM guarantees `argv[0]` is a valid null-terminated UTF-16 service name when `argc > 0`.
        let first = unsafe { *argv };
        if !first.is_null() {
            first.cast_const()
        } else {
            w!("GhostHandSvc")
        }
    } else {
        w!("GhostHandSvc")
    };
    // SAFETY: the service name and callback are valid for the process lifetime.
    let handle =
        unsafe { RegisterServiceCtrlHandlerExW(name_ptr, Some(control_ex), ptr::null_mut()) };
    if handle.is_null() {
        let err = io::Error::last_os_error();
        log_service_diag(
            &original.layout,
            &format!("RegisterServiceCtrlHandlerExW failed: {err}"),
        );
        return;
    }
    STATUS_HANDLE.store(handle, Ordering::Release);

    // 先立即上报 SERVICE_START_PENDING，再初始化日志与 Tokio 运行时，防止 SCM 握手超时。
    let _ = report_status(handle, SERVICE_START_PENDING, 0, 15_000);

    // Session 0 服务模式下丢弃 stdout/stderr 日志，避免写入无效控制台句柄。
    let _ = tracing_subscriber::fmt()
        .with_writer(io::sink)
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .json()
        .try_init();

    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            log_service_diag(
                &original.layout,
                &format!("tokio runtime build failed in service_main: {err}"),
            );
            let _ = report_status(handle, SERVICE_STOPPED, 0, 0);
            return;
        }
    };

    let mut cfg = original.clone();
    let config = cfg.layout.bootstrap.join(CONFIG_FILE);
    if config.is_file() {
        // SCM does not inherit the installer process's environment. Keep the
        // node key out of the service command line, including on reinstall.
        cfg.core_args = vec!["--config".into(), config.to_string_lossy().into_owned()];
    }
    let (events_tx, events_rx) = mpsc::channel(64);
    let _ = EVENTS_TX.set(events_tx);
    let (shutdown_tx, shutdown_rx) = watch::channel(STOP_REQUESTED.load(Ordering::Acquire));
    let _ = STOP_TX.set(shutdown_tx);

    let accepted = SERVICE_ACCEPT_STOP
        | SERVICE_ACCEPT_SHUTDOWN
        | SERVICE_ACCEPT_SESSIONCHANGE
        | SERVICE_ACCEPT_POWEREVENT;
    if !report_status(handle, SERVICE_RUNNING, accepted, 0) {
        let err = io::Error::last_os_error();
        log_service_diag(
            &original.layout,
            &format!("SetServiceStatus(SERVICE_RUNNING) failed: {err}"),
        );
        let _ = report_status(handle, SERVICE_STOPPED, 0, 0);
        return;
    }

    runtime.block_on(async {
        run_supervisor(cfg, events_rx, shutdown_rx).await;
    });

    if STOP_REQUESTED.load(Ordering::Acquire) {
        let uninstall = read_op_intent(&original.layout)
            .is_some_and(|intent| intent.stage == "uninstall_accepted");
        if uninstall {
            remove_config(&original.layout);
        }
    }
    let _ = report_status(handle, SERVICE_STOPPED, 0, 0);
}
