//! SFTP v3 over the authenticated OpenSSH subsystem. Paths and file data are
//! length-prefixed binary fields. No shell, PTY or remote executable is needed.
use super::{error, valid_name, Entry, MAX_ENTRIES};
use std::io::{self, ErrorKind};
use std::process::Stdio;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::process::{Child, Command};

const STATUS: u8 = 101;
const HANDLE: u8 = 102;
const DATA: u8 = 103;
const NAME: u8 = 104;
const ATTRS: u8 = 105;
const BLOCK: usize = 32 * 1024;

#[derive(Default)]
struct Packet(Vec<u8>);
impl Packet {
    fn number(mut self, n: u32) -> Self {
        self.0.extend_from_slice(&n.to_be_bytes());
        self
    }
    fn offset(mut self, n: u64) -> Self {
        self.0.extend_from_slice(&n.to_be_bytes());
        self
    }
    fn string(mut self, s: impl AsRef<[u8]>) -> Self {
        let bytes = s.as_ref();
        self.0
            .extend_from_slice(&(bytes.len() as u32).to_be_bytes());
        self.0.extend_from_slice(bytes);
        self
    }
}
fn path(name: &str) -> Packet {
    Packet::default().string(name)
}

struct Reply {
    data: Vec<u8>,
    pos: usize,
}

impl Reply {
    fn take(&mut self, n: usize) -> io::Result<&[u8]> {
        if n > self.data.len() - self.pos {
            return Err(error("SFTP 响应不完整。"));
        }
        self.pos += n;
        Ok(&self.data[self.pos - n..self.pos])
    }
    fn number(&mut self) -> io::Result<u32> {
        Ok(u32::from_be_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn bytes(&mut self) -> io::Result<&[u8]> {
        let n = self.number()?;
        self.take(n as usize)
    }
    fn text(&mut self) -> io::Result<String> {
        String::from_utf8(self.bytes()?.to_owned()).map_err(|_| error("SFTP 文件名不是 UTF-8。"))
    }
    fn attrs(&mut self, name: String) -> io::Result<Entry> {
        let flags = self.number()?;
        let size = if flags & 1 != 0 {
            u64::from_be_bytes(self.take(8)?.try_into().unwrap())
        } else {
            0
        };
        if flags & 2 != 0 {
            self.take(8)?;
        }
        let mode = if flags & 4 != 0 { self.number()? } else { 0 };
        let modified = if flags & 8 != 0 {
            self.number()?;
            u64::from(self.number()?) * 1000
        } else {
            0
        };
        if flags & 0x80000000 != 0 {
            for _ in 0..self.number()? {
                self.bytes()?;
                self.bytes()?;
            }
        }
        let kind = match mode & 0o170000 {
            0o040000 => "dir",
            0o100000 => "file",
            0o120000 => "link",
            _ => "other",
        };
        Ok(Entry {
            name,
            kind,
            size,
            mode,
            modified,
        })
    }
}

pub struct Client {
    child: Option<Child>,
    input: Box<dyn AsyncWrite + Send + Unpin>,
    output: Box<dyn AsyncRead + Send + Unpin>,
    id: u32,
    atomic_rename: bool,
}

impl Client {
    pub async fn open(mut command: Command) -> io::Result<Self> {
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        #[cfg(windows)]
        command.creation_flags(0x0800_0000);
        let mut child = command.spawn()?;
        let input = child.stdin.take().ok_or_else(|| error("无法打开 SFTP 输入。"))?;
        let output = child.stdout.take().ok_or_else(|| error("无法打开 SFTP 输出。"))?;
        Self::start(Some(child), input, output).await
    }

    pub(super) async fn start(
        child: Option<Child>,
        input: impl AsyncWrite + Send + Unpin + 'static,
        output: impl AsyncRead + Send + Unpin + 'static,
    ) -> io::Result<Self> {
        let mut client = Self {
            child,
            input: Box::new(input),
            output: Box::new(output),
            id: 0,
            atomic_rename: false,
        };
        client.input.write_all(&[0, 0, 0, 5, 1, 0, 0, 0, 3]).await?;
        let mut reply = client
            .receive()
            .await
            .map_err(|_| error("无法启动 SSH 文件子系统，请检查 SFTP 配置和连接。"))?;
        if reply.take(1)?[0] != 2 || reply.number()? != 3 {
            return Err(error("需要 SFTP v3。"));
        }
        while reply.pos < reply.data.len() {
            let rename = reply.bytes()? == b"posix-rename@openssh.com";
            if reply.bytes()? == b"1" && rename {
                client.atomic_rename = true;
            }
        }
        Ok(client)
    }

    pub fn is_alive(&mut self) -> bool {
        self.child.as_mut().map_or(true, |child| matches!(child.try_wait(), Ok(None)))
    }

    async fn receive(&mut self) -> io::Result<Reply> {
        let size = self.output.read_u32().await? as usize;
        if !(5..=512 * 1024).contains(&size) {
            return Err(error("SFTP 数据包大小无效。"));
        }
        let mut data = vec![0; size];
        self.output.read_exact(&mut data).await?;
        Ok(Reply { data, pos: 0 })
    }

    async fn request(&mut self, op: u8, packet: Packet, expected: u8) -> io::Result<Reply> {
        self.id = self.id.wrapping_add(1);
        let mut data = Packet::default().number(5 + packet.0.len() as u32);
        data.0.push(op);
        data = data.number(self.id);
        data.0.extend(packet.0);
        self.input.write_all(&data.0).await?;
        let mut reply = self.receive().await?;
        let kind = reply.take(1)?[0];
        if reply.number()? != self.id {
            return Err(error("SFTP 响应标识不匹配。"));
        }
        if kind == STATUS {
            match reply.number()? {
                0 if expected == STATUS => (),
                // SSH_FX_EOF terminates READDIR. A closed pipe must still fail.
                1 if op == 12 => {
                    return Ok(Reply {
                        data: vec![0; 4],
                        pos: 0,
                    })
                }
                1 => return Err(error("SFTP 文件意外结束。")),
                2 => return Err(io::Error::new(ErrorKind::NotFound, "文件或目录不存在。")),
                3 => {
                    return Err(io::Error::new(
                        ErrorKind::PermissionDenied,
                        "没有访问权限。",
                    ))
                }
                8 => return Err(error("远程 SFTP 不支持该操作。")),
                _ => {
                    return Err(error(
                        "SFTP 操作失败，请检查路径、权限、可用空间和目标是否已存在。",
                    ))
                }
            }
        }
        if kind != expected {
            return Err(error("意外的 SFTP 响应类型。"));
        }
        Ok(reply)
    }

    async fn close(&mut self, handle: &[u8]) -> io::Result<()> {
        self.request(4, Packet::default().string(handle), STATUS)
            .await?;
        Ok(())
    }

    pub async fn canonical(&mut self, name: &str) -> io::Result<String> {
        let mut reply = self.request(16, path(name), NAME).await?;
        if reply.number()? != 1 {
            return Err(error("SFTP 路径无效。"));
        }
        reply.text()
    }

    pub async fn stat(&mut self, name: &str) -> io::Result<Entry> {
        self.request(7, path(name), ATTRS)
            .await?
            .attrs(String::new())
    }

    pub async fn list(&mut self, dir: &str) -> io::Result<Vec<Entry>> {
        let handle = self
            .request(11, path(dir), HANDLE)
            .await?
            .bytes()?
            .to_owned();
        let mut entries = Vec::new();
        loop {
            let mut reply = self
                .request(12, Packet::default().string(&handle), NAME)
                .await?;
            let count = reply.number()?;
            if count == 0 {
                break;
            }
            for _ in 0..count {
                let raw_name = reply.bytes()?.to_owned();
                reply.bytes()?; // longname
                let parsed_name = String::from_utf8(raw_name).ok();
                let item = reply.attrs(parsed_name.clone().unwrap_or_default())?;
                let Some(name) = parsed_name else {
                    continue;
                };
                if matches!(name.as_str(), "." | "..") || !valid_name(&name, false) {
                    continue;
                }
                if entries.len() >= MAX_ENTRIES {
                    return Err(error("目录项目过多。"));
                }
                entries.push(item);
            }
        }
        self.close(&handle).await?;
        Ok(entries)
    }

    pub async fn read(&mut self, name: &str, offset: u64, length: usize) -> io::Result<Vec<u8>> {
        let handle = self
            .request(3, path(name).number(1).number(0), HANDLE)
            .await?
            .bytes()?
            .to_owned();
        let mut data = Vec::with_capacity(length);
        while data.len() < length {
            let count = BLOCK.min(length - data.len());
            let packet = Packet::default()
                .string(&handle)
                .offset(offset + data.len() as u64)
                .number(count as u32);
            let mut reply = self.request(5, packet, DATA).await?;
            let bytes = reply.bytes()?;
            if bytes.is_empty() || bytes.len() > count {
                return Err(error("SFTP 读取长度错误。"));
            }
            data.extend_from_slice(bytes);
        }
        self.close(&handle).await?;
        Ok(data)
    }

    pub async fn write(&mut self, name: &str, offset: u64, bytes: &[u8]) -> io::Result<()> {
        // WRITE | CREAT | EXCL on first block, never truncate an existing path.
        let flags = if offset == 0 { 2 | 8 | 32 } else { 2 };
        let handle = self
            .request(3, path(name).number(flags).number(4).number(0o600), HANDLE)
            .await?
            .bytes()?
            .to_owned();
        for (i, chunk) in bytes.chunks(BLOCK).enumerate() {
            let packet = Packet::default()
                .string(&handle)
                .offset(offset + (i * BLOCK) as u64)
                .string(chunk);
            self.request(6, packet, STATUS).await?;
        }
        self.close(&handle).await
    }

    pub async fn set_mode(&mut self, name: &str, mode: u32) -> io::Result<()> {
        self.request(9, path(name).number(4).number(mode & 0o777), STATUS)
            .await?;
        Ok(())
    }
    pub async fn mkdir(&mut self, name: &str) -> io::Result<()> {
        self.request(14, path(name).number(0), STATUS).await?;
        Ok(())
    }
    pub async fn remove(&mut self, name: &str, dir: bool) -> io::Result<()> {
        self.request(if dir { 15 } else { 13 }, path(name), STATUS)
            .await?;
        Ok(())
    }
    pub async fn rename(&mut self, from: &str, to: &str, replace: bool) -> io::Result<()> {
        if replace {
            if !self.atomic_rename {
                return Err(error("远端不支持原子替换，已保留原文件。"));
            }
            self.request(
                200,
                path("posix-rename@openssh.com").string(from).string(to),
                STATUS,
            )
            .await?;
        } else {
            self.request(18, path(from).string(to), STATUS).await?;
        }
        Ok(())
    }
}
