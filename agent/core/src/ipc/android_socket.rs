//! Android IPC authentication and LocalSocket / loopback fallback boundary matching
//! `frontend/core/cmd/core/helper_android_agent.go` and `CoreIpcClient.kt` (Stage 4 C02).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::RwLock;

use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use subtle::ConstantTimeEq;

type HmacSha256 = Hmac<Sha256>;

pub const ANDROID_LOCAL_SOCKET_NAME: &str = "ghosthand-core";
pub const ANDROID_IPC_FILE: &str = "ghosthand-ipc.json";
pub const ANDROID_PACKAGE: &str = "com.ghosthand.agent";

/// Publish into the existing package directory using directory-fd syscalls (`openat`/`renameat`)
/// so a package-controlled path cannot redirect a root write, and ensure UID/mode/SELinux match
/// the parent app directory (with `/system/bin/chcon` fallback matching Go `publishAndroidIPC`).
#[cfg(unix)]
pub(super) fn publish_descriptor(path: &std::path::Path, data: &[u8]) -> std::io::Result<()> {
    use std::ffi::CString;
    use std::fs::{File, OpenOptions};
    use std::io::{self, Write};
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

    let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let name = path.file_name().ok_or(io::ErrorKind::InvalidInput)?;
    let dir = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(parent)?;
    let uid = dir.metadata()?.uid();
    if uid < 10000 {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let dir_fd = dir.as_raw_fd();
    let tmp_name = format!(".ghosthand-ipc-{}", gh_protocol::new_id());
    let c_tmp = CString::new(tmp_name.as_bytes()).map_err(|_| io::ErrorKind::InvalidInput)?;
    let c_dst = CString::new(name.as_bytes()).map_err(|_| io::ErrorKind::InvalidInput)?;

    // SAFETY: `dir_fd` is a valid directory fd and `c_tmp` is NUL-terminated.
    let raw_fd = unsafe {
        libc::openat(
            dir_fd,
            c_tmp.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o600 as libc::c_uint,
        )
    };
    if raw_fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `raw_fd` was just returned by `openat` and is owned by `file`.
    let mut file = unsafe { File::from_raw_fd(raw_fd) };
    let result = (|| -> io::Result<()> {
        file.write_all(data)?;
        let fd = file.as_raw_fd();
        // SAFETY: `fd` and `dir_fd` remain open for the duration of this closure.
        unsafe {
            if libc::fchown(fd, uid, uid) != 0 {
                return Err(io::Error::last_os_error());
            }
            if libc::fchmod(fd, 0o600) != 0 {
                return Err(io::Error::last_os_error());
            }
        }
        #[cfg(any(target_os = "linux", target_os = "android"))]
        sync_selinux_label(dir_fd, fd)?;
        file.sync_all()?;
        // SAFETY: both `c_tmp` and `c_dst` are valid NUL-terminated names inside `dir_fd`.
        if unsafe { libc::renameat(dir_fd, c_tmp.as_ptr(), dir_fd, c_dst.as_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    })();
    if result.is_err() {
        // SAFETY: best-effort cleanup of temp file in `dir_fd`.
        unsafe {
            libc::unlinkat(dir_fd, c_tmp.as_ptr(), 0);
        }
    }
    result
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn read_selinux_label(fd: std::os::fd::RawFd) -> std::io::Result<Vec<u8>> {
    let key = c"security.selinux".as_ptr();
    let mut buf = vec![0u8; 1024];
    // SAFETY: `fd` is open and `buf` has valid writable length.
    let n = unsafe { libc::fgetxattr(fd, key, buf.as_mut_ptr().cast(), buf.len()) };
    if n < 0 {
        return Err(std::io::Error::last_os_error());
    }
    if n == 0 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "empty SELinux label",
        ));
    }
    buf.truncate(n as usize);
    Ok(buf)
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn sync_selinux_label(dir_fd: std::os::fd::RawFd, file_fd: std::os::fd::RawFd) -> std::io::Result<()> {
    let is_android = cfg!(any(
        target_os = "android",
        all(target_os = "linux", feature = "android-module")
    ));
    let expected = match read_selinux_label(dir_fd) {
        Ok(label) => label,
        Err(err) if !is_android => {
            // Non-SELinux Linux hosts (e.g. desktop tests) may return ENODATA/EOPNOTSUPP.
            let _ = err;
            return Ok(());
        }
        Err(err) => return Err(err),
    };
    if read_selinux_label(file_fd).ok().as_deref() == Some(expected.as_slice()) {
        return Ok(());
    }
    let key = c"security.selinux".as_ptr();
    // SAFETY: `file_fd` is open and `expected` is valid for `expected.len()` bytes.
    let rc = unsafe { libc::fsetxattr(file_fd, key, expected.as_ptr().cast(), expected.len(), 0) };
    if rc != 0 {
        let first_err = std::io::Error::last_os_error();
        let label_str = String::from_utf8_lossy(&expected)
            .trim_end_matches('\0')
            .to_owned();
        let target = format!("/proc/{}/fd/{file_fd}", std::process::id());
        if let Err(chcon_err) = crate::platform::android::android_command("chcon", &[&label_str, &target]) {
            return Err(std::io::Error::new(
                first_err.kind(),
                format!("set SELinux label failed ({first_err}); chcon fallback failed: {chcon_err}"),
            ));
        }
    }
    let actual = read_selinux_label(file_fd)?;
    if actual != expected {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "Android IPC file did not retain the app SELinux label",
        ));
    }
    Ok(())
}

/// Verify an existing `ghosthand-ipc.json` has exact `0600`, app `uid:uid`, matching SELinux label,
/// and exact expected payload bytes (matching Go `validAndroidIPC`).
#[cfg(unix)]
pub(super) fn valid_descriptor(path: &std::path::Path, expected_data: &[u8]) -> bool {
    use std::ffi::CString;
    use std::fs::{File, OpenOptions};
    use std::io::Read;
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return false;
    };
    let Ok(dir) = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(parent)
    else {
        return false;
    };
    let Ok(dir_meta) = dir.metadata() else {
        return false;
    };
    let uid = dir_meta.uid();
    if uid < 10000 {
        return false;
    }
    let Ok(c_name) = CString::new(name.as_bytes()) else {
        return false;
    };
    let dir_fd = dir.as_raw_fd();
    // SAFETY: `dir_fd` is an open directory fd and `c_name` is NUL-terminated.
    let raw_fd = unsafe {
        libc::openat(
            dir_fd,
            c_name.as_ptr(),
            libc::O_RDONLY | libc::O_NONBLOCK | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if raw_fd < 0 {
        return false;
    }
    // SAFETY: `raw_fd` was returned by `openat`.
    let file = unsafe { File::from_raw_fd(raw_fd) };
    let Ok(meta) = file.metadata() else {
        return false;
    };
    if !meta.is_file() || (meta.mode() & 0o7777) != 0o600 || meta.uid() != uid || meta.gid() != uid {
        return false;
    }
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        let is_android = cfg!(any(
            target_os = "android",
            all(target_os = "linux", feature = "android-module")
        ));
        if is_android {
            match (read_selinux_label(dir_fd), read_selinux_label(file.as_raw_fd())) {
                (Ok(parent_label), Ok(file_label)) if parent_label == file_label => {}
                _ => return false,
            }
        }
    }
    let mut actual = Vec::with_capacity(expected_data.len() + 1);
    if file
        .take((expected_data.len() + 1) as u64)
        .read_to_end(&mut actual)
        .is_err()
    {
        return false;
    }
    actual == expected_data
}

#[cfg(not(unix))]
pub(super) fn publish_descriptor(path: &std::path::Path, data: &[u8]) -> std::io::Result<()> {
    std::fs::write(path, data)
}

#[cfg(not(unix))]
pub(super) fn valid_descriptor(path: &std::path::Path, expected_data: &[u8]) -> bool {
    std::fs::read(path).map(|b| b == expected_data).unwrap_or(false)
}

/// Bind Linux/Android abstract Unix domain socket `@ghosthand-core` matching Go `net.Listen("unix", "@ghosthand-core")`.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub(super) fn bind_android_local_socket() -> std::io::Result<tokio::net::UnixListener> {
    #[cfg(target_os = "linux")]
    use std::os::linux::net::SocketAddrExt;
    #[cfg(target_os = "android")]
    use std::os::android::net::SocketAddrExt;
    use std::os::unix::net::{SocketAddr, UnixListener as StdUnixListener};

    let addr = SocketAddr::from_abstract_name(ANDROID_LOCAL_SOCKET_NAME)?;
    let std_listener = StdUnixListener::bind_addr(&addr)?;
    std_listener.set_nonblocking(true)?;
    tokio::net::UnixListener::from_std(std_listener)
}

/// Verify an incoming Android abstract LocalSocket peer belongs to the expected app UID.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub(super) fn verify_unix_peer_uid(stream: &tokio::net::UnixStream) -> bool {
    let Ok(expected_uid) = crate::platform::android::android_helper_uid() else {
        return false;
    };
    match stream.peer_cred() {
        Ok(cred) => cred.uid() == expected_uid,
        Err(_) => false,
    }
}

/// Compute bidirectional HMAC-SHA256 proof byte-identical to Go `androidProof(nonce, role, challenge)`:
/// `hex(HMAC-SHA256(key=nonce, msg=role + ":" + challenge))`.
pub fn android_proof(nonce: &str, role: &str, challenge: &str) -> String {
    let mut mac = HmacSha256::new_from_slice(nonce.as_bytes()).expect("hmac accepts any key len");
    mac.update(role.as_bytes());
    mac.update(b":");
    mac.update(challenge.as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AndroidRegisterParams {
    #[serde(alias = "Challenge")]
    pub challenge: String,
    #[serde(alias = "Proof")]
    pub proof: String,
    #[serde(alias = "Android", default)]
    pub android: bool,
    #[serde(alias = "Tasks", default)]
    pub tasks: bool,
    #[serde(alias = "MCP", default)]
    pub mcp: bool,
    #[serde(alias = "Audio", default)]
    pub audio: bool,
    #[serde(default)]
    pub audio_queue: bool,
    #[serde(default)]
    pub accessibility_ready: bool,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub methods: Vec<String>,
    #[serde(default)]
    pub tools: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AndroidRegisterReply {
    pub ok: bool,
    pub proof: String,
    pub idle_heartbeat_sec: i32,
    pub screen_off_heartbeat_sec: i32,
    pub accessibility_heartbeat: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AndroidIpcDescriptor {
    pub port: u16,
    pub nonce: String,
}

/// Verify Android APK `helper.register` params and produce Core's counter-proof reply.
pub fn verify_android_registration(
    nonce: &str,
    params: &AndroidRegisterParams,
) -> Result<AndroidRegisterReply, &'static str> {
    if !params.android || !params.tasks {
        return Err("unsupported registration capabilities");
    }
    if params.challenge.len() != 64 {
        return Err("invalid challenge length (expected 64 hex chars)");
    }
    let expected = android_proof(nonce, "helper", &params.challenge);
    if expected.len() != params.proof.len()
        || !bool::from(expected.as_bytes().ct_eq(params.proof.as_bytes()))
    {
        return Err("invalid registration proof");
    }
    Ok(AndroidRegisterReply {
        ok: true,
        proof: android_proof(nonce, "core", &params.challenge),
        idle_heartbeat_sec: 45,
        screen_off_heartbeat_sec: 90,
        accessibility_heartbeat: true,
    })
}

/// Connection-instance isolated Android IPC state tracker preventing late replies from a stale
/// socket instance from matching a newer request (Stage 4 C02).
#[derive(Default)]
pub struct AndroidHelperRegistry {
    instance_seq: AtomicU64,
    active_instance: RwLock<Option<u64>>,
    capabilities: RwLock<HashMap<u64, AndroidRegisterParams>>,
}

impl AndroidHelperRegistry {
    pub fn register(&self, params: AndroidRegisterParams) -> u64 {
        let id = self.instance_seq.fetch_add(1, Ordering::SeqCst) + 1;
        self.capabilities.write().expect("android ipc lock").insert(id, params);
        *self.active_instance.write().expect("android ipc lock") = Some(id);
        id
    }

    pub fn is_active(&self, instance_id: u64) -> bool {
        *self.active_instance.read().expect("android ipc lock") == Some(instance_id)
    }

    pub fn disconnect(&self, instance_id: u64) {
        let mut active = self.active_instance.write().expect("android ipc lock");
        if *active == Some(instance_id) {
            *active = None;
        }
        self.capabilities.write().expect("android ipc lock").remove(&instance_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn android_bidirectional_hmac_challenge_matches_go_spec() {
        let nonce = "test-nonce-0123456789abcdef";
        let challenge = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let helper_proof = android_proof(nonce, "helper", challenge);
        let req = AndroidRegisterParams {
            challenge: challenge.into(),
            proof: helper_proof,
            android: true,
            tasks: true,
            mcp: true,
            audio: true,
            audio_queue: true,
            accessibility_ready: true,
            version: "2.0.0".into(),
            methods: Vec::new(),
            tools: Vec::new(),
        };
        let reply = verify_android_registration(nonce, &req).unwrap();
        assert!(reply.ok);
        assert_eq!(reply.proof, android_proof(nonce, "core", challenge));
        assert_eq!(reply.idle_heartbeat_sec, 45);
        assert_eq!(reply.screen_off_heartbeat_sec, 90);
    }
}
