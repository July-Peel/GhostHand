//! Bridge the Windows service lifecycle to the existing supervisor.

use std::{io, ptr, sync::OnceLock};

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
static STOP: Notify = Notify::const_new();
const CONFIG_FILE: &str = "ghosthand-service.json";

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

unsafe extern "system" fn control(code: u32) {
    if matches!(code, SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN) {
        STOP.notify_one();
    }
}

unsafe extern "system" fn service_main(_: u32, _: *mut *mut u16) {
    let Some((runtime, original)) = SERVICE.get() else {
        return;
    };
    // SAFETY: the service name and callback are valid for the process lifetime.
    let handle = unsafe { RegisterServiceCtrlHandlerW(w!("GhostHandSvc"), Some(control)) };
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
    let (_events_tx, events_rx) = mpsc::channel(64);
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    if !report(
        SERVICE_RUNNING,
        SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN,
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
