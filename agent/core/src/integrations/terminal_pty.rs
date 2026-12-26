//! Real pseudo-terminal backends: Windows ConPTY (`CreatePseudoConsole`) and Unix `openpty`.
//!
//! A PTY makes interactive shells behave like a local console (prompt colouring, line editing,
//! `stty`-aware programs) and lets `terminal.resize` change the real kernel window size instead of
//! only updating local metadata. When no PTY can be created the manager degrades to plain pipes and
//! records that through [`PtySpawn::used_pty`] so capability reports stay honest.

use std::process::Stdio;

use tokio::process::Command;

/// Shell child process abstraction covering `tokio::process::Child` and raw ConPTY children.
pub(crate) enum TerminalChild {
    /// Standard tokio child (pipe fallback and Unix PTY).
    Std(tokio::process::Child),
    /// Raw Win32 process created with the pseudo-console attribute list.
    #[cfg(windows)]
    Raw(conpty::RawProcess),
}

impl TerminalChild {
    /// Operating-system process id when the platform exposes one.
    pub(crate) fn id(&self) -> Option<u32> {
        match self {
            Self::Std(child) => child.id(),
            #[cfg(windows)]
            Self::Raw(process) => Some(process.pid()),
        }
    }

    /// Await process exit and return the exit code when known.
    pub(crate) async fn wait(&mut self) -> Option<i32> {
        match self {
            Self::Std(child) => child.wait().await.ok().and_then(|status| status.code()),
            #[cfg(windows)]
            Self::Raw(process) => process.wait().await,
        }
    }

    /// Terminate the process immediately.
    pub(crate) async fn kill(&mut self) {
        match self {
            Self::Std(child) => {
                let _ = child.kill().await;
            }
            #[cfg(windows)]
            Self::Raw(process) => process.kill(),
        }
    }
}

/// IO endpoints attached to a spawned shell.
pub(crate) enum TerminalIo {
    /// Single merged master-side stream (real pseudo-terminal).
    Pty {
        /// Master-side reader (merged shell output).
        reader: Box<dyn tokio::io::AsyncRead + Unpin + Send>,
        /// Master-side writer (shell input).
        writer: Box<dyn tokio::io::AsyncWrite + Unpin + Send>,
        /// Backend specific resize control.
        control: PtyControl,
    },
    /// Separate stdio pipes (no pseudo-terminal available).
    Pipes {
        /// Child standard input.
        stdin: tokio::process::ChildStdin,
        /// Child standard output.
        stdout: tokio::process::ChildStdout,
        /// Child standard error.
        stderr: tokio::process::ChildStderr,
    },
}

/// Backend specific PTY control channel.
pub(crate) enum PtyControl {
    #[cfg(windows)]
    Windows(conpty::ConPtyHandle),
    #[cfg(unix)]
    Unix(unix_pty::UnixPtyHandle),
}

impl PtyControl {
    /// Apply a real window size change to the kernel pseudo-terminal.
    pub(crate) fn resize(&self, cols: u16, rows: u16) -> Result<(), String> {
        match self {
            #[cfg(windows)]
            Self::Windows(handle) => handle.resize(cols, rows),
            #[cfg(unix)]
            Self::Unix(handle) => handle.resize(cols, rows),
        }
    }
}

/// Result of attempting to spawn a shell on a pseudo-terminal.
pub(crate) struct PtySpawn {
    /// Shell IO endpoints (PTY master or pipe triple).
    pub(crate) io: TerminalIo,
    /// Child process owning the slave side (with pipes attached in the fallback case).
    pub(crate) child: TerminalChild,
    /// Whether `io` is a real pseudo-terminal.
    pub(crate) used_pty: bool,
}

/// Linux 本机和 SSH 中转共用交互终端启动逻辑。只在目标机上选择 Shell，
/// 用 exec 保留 PTY 的会话进程，并让 Bash 正常加载用户的 ~/.bashrc。
pub(super) const INTERACTIVE_UNIX_SHELL: &str = r#"
export TERM=xterm-256color
case "$HOME" in
    /*) cd "$HOME" 2>/dev/null || : ;;
esac
for shell in /bin/bash /usr/bin/bash; do
    if [ -f "$shell" ] && [ -x "$shell" ]; then
        export SHELL="$shell" PS1='\h:\w\$ '
        exec "$shell" -i
    fi
done
export SHELL=/bin/sh
exec /bin/sh -i
"#;

/// Build the native shell command without stdio wiring.
fn shell_std_command(shell: Option<gh_protocol::TerminalShell>) -> std::process::Command {
    #[cfg(windows)]
    {
        match shell.unwrap_or(gh_protocol::TerminalShell::Cmd) {
            gh_protocol::TerminalShell::Powershell => {
                let mut c = std::process::Command::new("powershell.exe");
                c.args(["-NoLogo", "-NoProfile", "-NoExit"]);
                c
            }
            gh_protocol::TerminalShell::Cmd | gh_protocol::TerminalShell::Sh => {
                std::process::Command::new("cmd.exe")
            }
        }
    }
    #[cfg(not(windows))]
    {
        if shell == Some(gh_protocol::TerminalShell::Powershell) {
            let mut c = std::process::Command::new("pwsh");
            c.arg("-i");
            return c;
        }
        let is_android = cfg!(any(
            target_os = "android",
            all(target_os = "linux", feature = "android-module")
        )) || crate::identity::current_platform() == gh_protocol::Platform::Android;
        if is_android {
            let mut c = std::process::Command::new("/system/bin/sh");
            c.env("TERM", "xterm-256color");
            c.env("SHELL", "/system/bin/sh");
            if std::env::var_os("HOME").is_none() {
                c.env("HOME", "/data/local/tmp");
            }
            c.arg("-i");
            return c;
        }
        let mut c = std::process::Command::new("/bin/sh");
        #[cfg(target_os = "linux")]
        {
            // systemd 启动的 Core 可能没有 HOME，Unix 下 home_dir 也会查询账号数据库。
            if let Some(home) = std::env::home_dir().filter(|dir| dir.is_absolute() && dir.is_dir()) {
                c.env("HOME", home);
            }
            c.args(["-c", INTERACTIVE_UNIX_SHELL]);
        }
        #[cfg(not(target_os = "linux"))]
        c.arg("-i");
        c
    }
}

/// Spawn the shell on a real pseudo-terminal, falling back to plain pipes when unsupported.
pub(crate) fn spawn_with_pty(
    shell: Option<gh_protocol::TerminalShell>,
    cols: u16,
    rows: u16,
) -> Result<PtySpawn, String> {
    let cmd = shell_std_command(shell);
    spawn_command_with_pty(cmd, cols, rows)
}

/// Spawn an arbitrary command (shell or `ssh`) attached to a real pseudo-terminal.
///
/// Running the SSH client on a local pseudo-terminal is what makes
/// `terminal.resize` reach the remote host: OpenSSH translates local console
/// size changes into RFC 4254 `window-change` requests on the session channel.
pub(crate) fn spawn_command_with_pty(
    cmd: std::process::Command,
    cols: u16,
    rows: u16,
) -> Result<PtySpawn, String> {
    #[cfg(windows)]
    {
        if let Ok(spawned) = conpty::spawn_command(&cmd, cols, rows) {
            return Ok(spawned);
        }
    }
    #[cfg(unix)]
    {
        if let Ok(spawned) = unix_pty::spawn_command(&cmd, cols, rows) {
            return Ok(spawned);
        }
    }
    let _ = (cols, rows);
    spawn_command_pipes(&cmd)
}

/// Pipe fallback used when no pseudo-terminal backend is available.
fn spawn_command_pipes(command: &std::process::Command) -> Result<PtySpawn, String> {
    let mut cmd = to_tokio_command(command);
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    unsafe {
        use std::os::unix::process::CommandExt;
        cmd.pre_exec(|| {
            // Independent process group so cancellation reaches grandchildren.
            if libc::setpgid(0, 0) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("spawn terminal shell failed: {e}"))?;
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| "terminal child stdin missing".to_owned())?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "terminal child stdout missing".to_owned())?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| "terminal child stderr missing".to_owned())?;
    Ok(PtySpawn {
        io: TerminalIo::Pipes {
            stdin,
            stdout,
            stderr,
        },
        child: TerminalChild::Std(child),
        used_pty: false,
    })
}

/// Rebuild a tokio command from a prepared standard command without consuming it,
/// so the same program/args/cwd/env can be retried on the pipe fallback.
fn to_tokio_command(command: &std::process::Command) -> Command {
    let mut cmd = Command::new(command.get_program());
    cmd.args(command.get_args());
    if let Some(dir) = command.get_current_dir() {
        cmd.current_dir(dir);
    }
    for (key, value) in command.get_envs() {
        match value {
            Some(value) => {
                cmd.env(key, value);
            }
            None => {
                cmd.env_remove(key);
            }
        }
    }
    cmd.kill_on_drop(true);
    cmd
}

/// Windows ConPTY backend implemented with direct FFI so the attribute list contract is explicit.
#[cfg(windows)]
mod conpty {
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::process::Command as StdCommand;
    use std::time::Duration;

    use super::{PtyControl, PtySpawn, TerminalChild, TerminalIo};

    type Handle = *mut core::ffi::c_void;

    const PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE: usize = 0x0002_0016;
    const STARTF_USESTDHANDLES: u32 = 0x0000_0100;
    const EXTENDED_STARTUPINFO_PRESENT: u32 = 0x0008_0000;
    const CREATE_UNICODE_ENVIRONMENT: u32 = 0x0000_0400;
    const INFINITE: u32 = 0xFFFF_FFFF;

    #[repr(C)]
    struct Coord {
        x: i16,
        y: i16,
    }

    #[repr(C)]
    struct StartupInfoW {
        cb: u32,
        reserved: *mut u16,
        desktop: *mut u16,
        title: *mut u16,
        x: u32,
        y: u32,
        x_size: u32,
        y_size: u32,
        x_chars: u32,
        y_chars: u32,
        fill_attribute: u32,
        flags: u32,
        show_window: u16,
        reserved2: u16,
        reserved2_ptr: *mut u8,
        std_input: Handle,
        std_output: Handle,
        std_error: Handle,
    }

    #[repr(C)]
    struct StartupInfoExW {
        startup: StartupInfoW,
        attribute_list: *mut core::ffi::c_void,
    }

    #[repr(C)]
    struct ProcessInformation {
        process: Handle,
        thread: Handle,
        process_id: u32,
        thread_id: u32,
    }

    #[repr(C)]
    struct SecurityAttributes {
        length: u32,
        security_descriptor: *mut core::ffi::c_void,
        inherit: i32,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn CreatePipe(
            read: *mut Handle,
            write: *mut Handle,
            attributes: *const SecurityAttributes,
            size: u32,
        ) -> i32;
        fn CreatePseudoConsole(
            size: Coord,
            input: Handle,
            output: Handle,
            flags: u32,
            con: *mut Handle,
        ) -> i32;
        fn ResizePseudoConsole(con: Handle, size: Coord) -> i32;
        fn ClosePseudoConsole(con: Handle);
        fn InitializeProcThreadAttributeList(
            list: *mut core::ffi::c_void,
            count: u32,
            flags: u32,
            size: *mut usize,
        ) -> i32;
        fn UpdateProcThreadAttribute(
            list: *mut core::ffi::c_void,
            flags: u32,
            attribute: usize,
            value: *const core::ffi::c_void,
            size: usize,
            previous: *mut core::ffi::c_void,
            return_size: *mut usize,
        ) -> i32;
        fn DeleteProcThreadAttributeList(list: *mut core::ffi::c_void);
        fn CreateProcessW(
            application: *const u16,
            command_line: *mut u16,
            process_attributes: *const core::ffi::c_void,
            thread_attributes: *const core::ffi::c_void,
            inherit_handles: i32,
            creation_flags: u32,
            environment: *const core::ffi::c_void,
            current_directory: *const u16,
            startup_info: *const StartupInfoExW,
            process_information: *mut ProcessInformation,
        ) -> i32;
        fn CloseHandle(handle: Handle) -> i32;
        fn WaitForSingleObject(handle: Handle, milliseconds: u32) -> u32;
        fn GetExitCodeProcess(handle: Handle, code: *mut u32) -> i32;
        fn TerminateProcess(handle: Handle, code: u32) -> i32;
    }

    fn last_error() -> u32 {
        std::io::Error::last_os_error()
            .raw_os_error()
            .unwrap_or(0) as u32
    }

    /// ConPTY handle wrapper that owns the `HPCON` and closes it on drop.
    pub(super) struct ConPtyHandle(Handle);

    // SAFETY: `HPCON` is an opaque console handle usable from any thread; the terminal manager
    // serialises access through its session lock.
    unsafe impl Send for ConPtyHandle {}
    unsafe impl Sync for ConPtyHandle {}

    impl ConPtyHandle {
        pub(super) fn resize(&self, cols: u16, rows: u16) -> Result<(), String> {
            let size = Coord {
                x: cols.max(1) as i16,
                y: rows.max(1) as i16,
            };
            // ResizePseudoConsole returns an HRESULT: S_OK (0) means success.
            if unsafe { ResizePseudoConsole(self.0, size) } == 0 {
                return Ok(());
            }
            Err(format!("ResizePseudoConsole failed (error {})", last_error()))
        }
    }

    impl Drop for ConPtyHandle {
        fn drop(&mut self) {
            unsafe { ClosePseudoConsole(self.0) };
        }
    }

    /// Raw Win32 process created with the pseudo-console attribute list.
    pub(crate) struct RawProcess {
        handle: OwnedHandle,
        pid: u32,
    }

    impl RawProcess {
        pub(crate) fn pid(&self) -> u32 {
            self.pid
        }

        pub(crate) fn kill(&self) {
            unsafe {
                TerminateProcess(self.handle.as_raw_handle(), 1);
            }
        }

        /// Block on the process handle off the async runtime and map the exit code.
        pub(crate) async fn wait(&mut self) -> Option<i32> {
            let raw = self.handle.as_raw_handle() as usize;
            let code = tokio::task::spawn_blocking(move || unsafe {
                WaitForSingleObject(raw as Handle, INFINITE);
                let mut code = 0u32;
                if GetExitCodeProcess(raw as Handle, &mut code) == 0 {
                    return None;
                }
                Some(code as i32)
            })
            .await
            .ok()
            .flatten();
            // Give ConPTY a moment to flush remaining output before it is torn down.
            tokio::time::sleep(Duration::from_millis(50)).await;
            code
        }
    }

    impl Drop for RawProcess {
        fn drop(&mut self) {
            unsafe {
                TerminateProcess(self.handle.as_raw_handle(), 1);
            }
        }
    }

    fn pipe_pair() -> Result<(Handle, Handle), String> {
        let mut read: Handle = std::ptr::null_mut();
        let mut write: Handle = std::ptr::null_mut();
        if unsafe { CreatePipe(&mut read, &mut write, std::ptr::null(), 0) } == 0 {
            return Err(format!("CreatePipe failed (error {})", last_error()));
        }
        Ok((read, write))
    }

    /// Spawn the prepared command attached to a fresh ConPTY.
    pub(super) fn spawn_command(
        cmd: &StdCommand,
        cols: u16,
        rows: u16,
    ) -> Result<PtySpawn, String> {
        let (input_read, input_write) = pipe_pair()?;
        let (output_read, output_write) = pipe_pair()?;
        let size = Coord {
            x: cols.max(1) as i16,
            y: rows.max(1) as i16,
        };
        let mut con: Handle = std::ptr::null_mut();
        // CreatePseudoConsole returns an HRESULT (S_OK == 0 == success).
        if unsafe { CreatePseudoConsole(size, input_read, output_write, 0, &mut con) } != 0 {
            unsafe {
                CloseHandle(input_read);
                CloseHandle(input_write);
                CloseHandle(output_read);
                CloseHandle(output_write);
            }
            return Err(format!(
                "CreatePseudoConsole failed (error {})",
                last_error()
            ));
        }
        // The pseudo-console owns these ends from now on.
        unsafe {
            CloseHandle(input_read);
            CloseHandle(output_write);
        }
        let handle = ConPtyHandle(con);

        let child = match spawn_attached(cmd, con) {
            Ok(child) => child,
            Err(err) => {
                drop(handle);
                unsafe {
                    CloseHandle(input_write);
                    CloseHandle(output_read);
                }
                return Err(err);
            }
        };

        let reader_file = unsafe { std::fs::File::from_raw_handle(output_read) };
        let writer_file = unsafe { std::fs::File::from_raw_handle(input_write) };
        let reader = tokio::fs::File::from_std(reader_file);
        let writer = tokio::fs::File::from_std(writer_file);

        Ok(PtySpawn {
            io: TerminalIo::Pty {
                reader: Box::new(reader),
                writer: Box::new(writer),
                control: PtyControl::Windows(handle),
            },
            child: TerminalChild::Raw(child),
            used_pty: true,
        })
    }

    /// Create the shell process bound to the pseudo-console through `PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE`.
    fn spawn_attached(cmd: &StdCommand, con: Handle) -> Result<RawProcess, String> {
        let mut attr_size = 0usize;
        unsafe {
            InitializeProcThreadAttributeList(std::ptr::null_mut(), 1, 0, &mut attr_size);
        }
        if attr_size == 0 {
            return Err("InitializeProcThreadAttributeList sizing failed".into());
        }
        let mut attr_buf = vec![0u8; attr_size];
        let attr = attr_buf.as_mut_ptr() as *mut core::ffi::c_void;
        if unsafe { InitializeProcThreadAttributeList(attr, 1, 0, &mut attr_size) } == 0 {
            return Err(format!(
                "InitializeProcThreadAttributeList failed (error {})",
                last_error()
            ));
        }
        let updated = unsafe {
            UpdateProcThreadAttribute(
                attr,
                0,
                PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE,
                // This attribute takes the HPCON itself, not the address of the handle.
                con,
                std::mem::size_of::<Handle>(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if updated == 0 {
            unsafe { DeleteProcThreadAttributeList(attr) };
            return Err(format!(
                "UpdateProcThreadAttribute(PSEUDOCONSOLE) failed (error {})",
                last_error()
            ));
        }

        let mut startup: StartupInfoExW = unsafe { std::mem::zeroed() };
        startup.startup.cb = std::mem::size_of::<StartupInfoExW>() as u32;
        // Leave the standard handles null for ConPTY to populate, even when
        // the parent process has redirected stdin/stdout/stderr.
        startup.startup.flags = STARTF_USESTDHANDLES;
        startup.attribute_list = attr;
        let mut info = ProcessInformation {
            process: std::ptr::null_mut(),
            thread: std::ptr::null_mut(),
            process_id: 0,
            thread_id: 0,
        };

        let mut command_line: Vec<u16> = quote_arg(cmd.get_program())
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        for arg in cmd.get_args() {
            command_line.pop();
            command_line.push(b' ' as u16);
            command_line.extend(quote_arg(arg).encode_utf16());
            command_line.push(0);
        }
        let cwd: Option<Vec<u16>> = cmd.get_current_dir().map(|dir| {
            dir.as_os_str()
                .encode_wide()
                .chain(std::iter::once(0))
                .collect()
        });
        // `CreateProcessW` ignores the `Stdio` wiring, so environment overrides
        // (for example `TERM` for the SSH client) must be materialised here.
        let env_block = build_env_block(cmd);
        let mut creation_flags = EXTENDED_STARTUPINFO_PRESENT;
        if env_block.is_some() {
            creation_flags |= CREATE_UNICODE_ENVIRONMENT;
        }

        let created = unsafe {
            CreateProcessW(
                std::ptr::null(),
                command_line.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                creation_flags,
                env_block
                    .as_ref()
                    .map_or(std::ptr::null(), |block| block.as_ptr() as *const core::ffi::c_void),
                cwd.as_ref().map_or(std::ptr::null(), |v| v.as_ptr()),
                &startup,
                &mut info,
            )
        };
        unsafe { DeleteProcThreadAttributeList(attr) };
        if created == 0 {
            return Err(format!(
                "CreateProcessW(ConPTY) failed (error {})",
                last_error()
            ));
        }
        unsafe { CloseHandle(info.thread) };
        let process = unsafe { OwnedHandle::from_raw_handle(info.process) };
        Ok(RawProcess {
            handle: process,
            pid: info.process_id,
        })
    }

    fn quote_arg(value: &std::ffi::OsStr) -> String {
        let text = value.to_string_lossy();
        if !text.is_empty() && !text.chars().any(|c| c.is_whitespace() || c == '"') {
            return text.into_owned();
        }
        let mut out = String::with_capacity(text.len() + 2);
        out.push('"');
        let mut backslashes = 0usize;
        for ch in text.chars() {
            match ch {
                '\\' => backslashes += 1,
                '"' => {
                    out.push_str(&"\\".repeat(backslashes * 2 + 1));
                    out.push('"');
                    backslashes = 0;
                }
                _ => {
                    out.push_str(&"\\".repeat(backslashes));
                    backslashes = 0;
                    out.push(ch);
                }
            }
        }
        out.push_str(&"\\".repeat(backslashes * 2));
        out.push('"');
        out
    }

    /// Materialise the inherited environment plus explicit overrides as the
    /// `CREATE_UNICODE_ENVIRONMENT` block `CreateProcessW` expects.
    ///
    /// Returns `None` when the command only inherits the parent environment,
    /// which keeps the default (null) behaviour without duplicating it.
    fn build_env_block(cmd: &StdCommand) -> Option<Vec<u16>> {
        let overrides: Vec<(&std::ffi::OsStr, Option<&std::ffi::OsStr>)> =
            cmd.get_envs().collect();
        if overrides.is_empty() {
            return None;
        }
        // Windows environment variable names are case-insensitive; keying by the
        // uppercased name keeps a later override from producing duplicates.
        let mut merged: std::collections::BTreeMap<String, (String, String)> =
            std::collections::BTreeMap::new();
        for (key, value) in std::env::vars_os() {
            let name = key.to_string_lossy().into_owned();
            merged.insert(
                name.to_ascii_uppercase(),
                (name, value.to_string_lossy().into_owned()),
            );
        }
        for (key, value) in overrides {
            let name = key.to_string_lossy().into_owned();
            let upper = name.to_ascii_uppercase();
            match value {
                Some(value) => {
                    merged.insert(upper, (name, value.to_string_lossy().into_owned()));
                }
                None => {
                    merged.remove(&upper);
                }
            }
        }
        let mut block: Vec<u16> = Vec::new();
        for (_, (name, value)) in merged {
            block.extend(format!("{name}={value}").encode_utf16());
            block.push(0);
        }
        block.push(0);
        Some(block)
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::{spawn_with_pty, TerminalIo};
    use gh_protocol::TerminalShell;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::time::{timeout, Duration};

    async fn check_interactive_shell(shell: TerminalShell, command: &[u8]) {
        let mut spawned = spawn_with_pty(Some(shell), 120, 32).unwrap();
        let TerminalIo::Pty {
            mut reader,
            mut writer,
            ..
        } = spawned.io
        else {
            panic!("{shell:?} fell back to pipes");
        };
        let mut output = Vec::new();
        let result = timeout(Duration::from_secs(15), async {
            let mut buf = [0; 4096];
            let mut sent = false;
            loop {
                let n = reader.read(&mut buf).await.unwrap();
                assert_ne!(n, 0, "{shell:?} closed before returning a result");
                output.extend_from_slice(&buf[..n]);
                if !sent && output.contains(&b'>') {
                    writer.write_all(command).await.unwrap();
                    writer.flush().await.unwrap();
                    output.clear();
                    sent = true;
                }
                // Only the evaluated result counts, never the echoed command.
                if sent && output.windows(5).any(|s| s == b"80235") {
                    break;
                }
            }
        })
        .await;
        spawned.child.kill().await;
        assert!(
            result.is_ok(),
            "{shell:?} timed out: {:?}",
            String::from_utf8_lossy(&output)
        );
    }

    #[tokio::test]
    async fn powershell_conpty_round_trip() {
        check_interactive_shell(TerminalShell::Powershell, b"12345 + 67890\r").await;
    }

    #[tokio::test]
    async fn cmd_conpty_round_trip() {
        check_interactive_shell(TerminalShell::Cmd, b"set /a 12345 + 67890\r").await;
    }
}

/// Unix `openpty` backend with `TIOCSWINSZ` resizes.
#[cfg(unix)]
mod unix_pty {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::process::Stdio;

    use super::{PtyControl, PtySpawn, TerminalChild, TerminalIo};

    /// Unix PTY handle carrying the master fd for `TIOCSWINSZ` resizes.
    pub(super) struct UnixPtyHandle {
        master: OwnedFd,
    }

    impl UnixPtyHandle {
        pub(super) fn resize(&self, cols: u16, rows: u16) -> Result<(), String> {
            let ws = libc::winsize {
                ws_row: rows.max(1),
                ws_col: cols.max(1),
                ws_xpixel: 0,
                ws_ypixel: 0,
            };
            let rc = unsafe { libc::ioctl(self.master.as_raw_fd(), libc::TIOCSWINSZ, &ws) };
            if rc != 0 {
                return Err(format!(
                    "ioctl(TIOCSWINSZ) failed: {}",
                    std::io::Error::last_os_error()
                ));
            }
            Ok(())
        }
    }

    /// Spawn the prepared command attached to a fresh `openpty` pair.
    pub(super) fn spawn_command(
        command: &std::process::Command,
        cols: u16,
        rows: u16,
    ) -> Result<PtySpawn, String> {
        let mut master_fd: libc::c_int = -1;
        let mut slave_fd: libc::c_int = -1;
        let mut ws = libc::winsize {
            ws_row: rows.max(1),
            ws_col: cols.max(1),
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let rc = unsafe {
            libc::openpty(
                &mut master_fd,
                &mut slave_fd,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut ws,
            )
        };
        if rc != 0 {
            return Err(format!(
                "openpty failed: {}",
                std::io::Error::last_os_error()
            ));
        }
        let master = unsafe { OwnedFd::from_raw_fd(master_fd) };
        let slave = unsafe { OwnedFd::from_raw_fd(slave_fd) };
        let slave_in = slave.try_clone().map_err(|e| e.to_string())?;
        let slave_out = slave.try_clone().map_err(|e| e.to_string())?;
        let slave_err = slave.try_clone().map_err(|e| e.to_string())?;

        let mut cmd = super::to_tokio_command(command);
        cmd.stdin(Stdio::from(std::fs::File::from(slave_in)))
            .stdout(Stdio::from(std::fs::File::from(slave_out)))
            .stderr(Stdio::from(std::fs::File::from(slave_err)))
            .kill_on_drop(true);
        unsafe {
            use std::os::unix::process::CommandExt;
            cmd.pre_exec(|| {
                // New session plus controlling terminal so job control and resize work.
                if libc::setsid() < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::ioctl(0, libc::TIOCSCTTY, 0) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = cmd
            .spawn()
            .map_err(|e| format!("spawn pty shell failed: {e}"))?;
        drop(slave);

        let reader_fd = master.try_clone().map_err(|e| e.to_string())?;
        let writer_fd = master.try_clone().map_err(|e| e.to_string())?;
        let reader = tokio::fs::File::from_std(std::fs::File::from(reader_fd));
        let writer = tokio::fs::File::from_std(std::fs::File::from(writer_fd));

        Ok(PtySpawn {
            io: TerminalIo::Pty {
                reader: Box::new(reader),
                writer: Box::new(writer),
                control: PtyControl::Unix(UnixPtyHandle { master }),
            },
            child: TerminalChild::Std(child),
            used_pty: true,
        })
    }
}
