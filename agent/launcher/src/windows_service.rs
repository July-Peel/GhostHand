//! Bridge the Windows service lifecycle to the existing supervisor.

use std::{io, ptr, sync::OnceLock};

use ghosthand_launcher::events::ServiceEvent;
use ghosthand_launcher::service::{read_op_intent, LauncherLayout};
use ghosthand_launcher::supervisor::{run_supervisor, SupervisorConfig};
use tokio::runtime::Handle;
use tokio::sync::{mpsc, watch, Notify};
use windows_sys::core::w;
use windows_sys::Win32::Foundation::ERROR_FAILED_SERVICE_CONTROLLER_CONNECT;
use windows_sys::Win32::System::Services::*;

// GhostHandSvc is the only service in this process. SCM invokes its callbacks
// on separate threads, which must not borrow the dispatcher's stack.
static SERVICE: OnceLock<(Handle, SupervisorConfig)> = OnceLock::new();
static EVENTS_TX: OnceLock<mpsc::Sender<ServiceEvent>> = OnceLock::new();
static STOP: Notify = Notify::const_new();
const CONFIG_FILE: &str = "ghosthand-service.json";
const WTS_CONSOLE_CONNECT: u32 = 1;
const WTS_CONSOLE_DISCONNECT: u32 = 2;
const WTS_REMOTE_CONNECT: u32 = 3;
const WTS_REMOTE_DISCONNECT: u32 = 4;
const WTS_SESSION_LOGON: u32 = 5;
const WTS_SESSION_LOGOFF: u32 = 6;
const WTS_SESSION_LOCK: u32 = 7;
const WTS_SESSION_UNLOCK: u32 = 8;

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

pub fn remove_config(layout: &LauncherLayout) {
    if let Err(e) = std::fs::remove_file(layout.bootstrap.join(CONFIG_FILE)) {
        if e.kind() != io::ErrorKind::NotFound {
            tracing::warn!(error = %e, "could not remove service configuration");
        }
    }
}

pub fn dispatch(cfg: &SupervisorConfig) -> io::Result<bool> {
    SERVICE
        .set((Handle::current(), cfg.clone()))
        .map_err(|_| io::Error::other("service dispatcher already initialized"))?;
    let table = [
        SERVICE_TABLE_ENTRYW {
            lpServiceName: w!("GhostHandSvc").cast_mut(),
            lpServiceProc: Some(service_main),
        },
        SERVICE_TABLE_ENTRYW {
            lpServiceName: ptr::null_mut(),
            lpServiceProc: None,
        },
    ];
    // SAFETY: the terminated table and static service name outlive this blocking call.
    if unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) } != 0 {
        return Ok(true);
    }
    let err = io::Error::last_os_error();
    if err.raw_os_error() == Some(ERROR_FAILED_SERVICE_CONTROLLER_CONNECT as i32) {
        Ok(false)
    } else {
        Err(err)
    }
}

/// 扩展 SCM 服务控制回调函数：处理停服、关机、交互会话切换与电源事件并转发给 Core。
unsafe extern "system" fn control_ex(
    code: u32,
    event_type: u32,
    _event_data: *mut core::ffi::c_void,
    _context: *mut core::ffi::c_void,
) -> u32 {
    if matches!(code, SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN) {
        STOP.notify_one();
        return 0;
    }
    if let Some(ev) = map_scm_event(code, event_type) {
        if let Some(tx) = EVENTS_TX.get() {
            let _ = tx.try_send(ev);
        }
    }
    0
}

unsafe extern "system" fn service_main(_: u32, _: *mut *mut u16) {
    let Some((runtime, original)) = SERVICE.get() else {
        return;
    };
    // SAFETY: the service name and callback are valid for the process lifetime.
    let handle = unsafe {
        RegisterServiceCtrlHandlerExW(
            w!("GhostHandSvc"),
            Some(control_ex),
            ptr::null_mut(),
        )
    };
    if handle.is_null() {
        return;
    }
    let report = |state, accepted, hint| {
        let status = SERVICE_STATUS {
            dwServiceType: SERVICE_WIN32_OWN_PROCESS,
            dwCurrentState: state,
            dwControlsAccepted: accepted,
            dwWaitHint: hint,
            dwCheckPoint: u32::from(hint != 0),
            ..Default::default()
        };
        // SAFETY: only this thread reports status, ending with SERVICE_STOPPED.
        unsafe { SetServiceStatus(handle, &status) != 0 }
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
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    if !report(
        SERVICE_RUNNING,
        SERVICE_ACCEPT_STOP
            | SERVICE_ACCEPT_SHUTDOWN
            | SERVICE_ACCEPT_SESSIONCHANGE
            | SERVICE_ACCEPT_POWEREVENT,
        0,
    ) {
        return;
    }
    runtime.block_on(async {
        let supervisor = run_supervisor(cfg, events_rx, shutdown_rx);
        tokio::pin!(supervisor);
        tokio::select! {
            _ = &mut supervisor => {}
            _ = STOP.notified() => {
                report(SERVICE_STOP_PENDING, 0, 15_000);
                let uninstall = read_op_intent(&original.layout)
                    .is_some_and(|intent| intent.stage == "uninstall_accepted");
                let _ = shutdown_tx.send(true);
                supervisor.await;
                if uninstall {
                    remove_config(&original.layout);
                }
            }
        }
    });
    report(SERVICE_STOPPED, 0, 0);
}
