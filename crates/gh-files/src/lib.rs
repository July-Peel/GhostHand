//! File manager operations shared by native agents and both SFTP transports.
mod local;
mod sftp;

use base64::{engine::general_purpose::STANDARD, Engine};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::io::{self, ErrorKind};
use tokio::process::Command;

const CHUNK: usize = 256 * 1024;
const PAGE: usize = 256;
const MAX_ENTRIES: usize = 100_000;

#[derive(Serialize, Deserialize)]
pub struct Call {
    pub id: String,
    pub target: String,
    pub generation: u64,
    pub request: Request,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub op: Operation,
    pub path: String,
    #[serde(default)]
    pub destination: String,
    #[serde(default)]
    pub offset: u64,
    #[serde(default)]
    pub data: String,
    #[serde(default)]
    pub transfer: String,
    #[serde(default)]
    pub expected: Option<Version>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub overwrite: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub sort_by: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub sort_desc: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub query: String,
}

fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Operation {
    List,
    Read,
    Write,
    Commit,
    Cancel,
    Copy,
    Move,
    Rename,
    Delete,
    Mkdir,
}

#[derive(Serialize, Deserialize, PartialEq)]
pub struct Version {
    size: u64,
    modified: u64,
}

#[derive(Serialize)]
struct Entry {
    name: String,
    kind: &'static str,
    size: u64,
    modified: u64,
    #[serde(skip)]
    mode: u32,
}

fn error(message: &str) -> io::Error {
    io::Error::other(message.to_owned())
}

fn valid_name(name: &str, windows: bool) -> bool {
    if name.is_empty() || matches!(name, "." | "..") || name.contains(['/', '\0']) {
        return false;
    }
    if !windows {
        return true;
    }
    let stem = name
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end()
        .to_ascii_uppercase();
    !name.contains(['\\', ':', '*', '?', '"', '<', '>', '|'])
        && !name.ends_with([' ', '.'])
        && !matches!(
            stem.as_str(),
            "CON" | "NUL" | "AUX" | "PRN" | "CONIN$" | "CONOUT$"
        )
        && !(stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.as_bytes()[3].is_ascii_digit())
}

fn check_path(path: &str, windows: bool, allow_root: bool) -> io::Result<()> {
    let relative = if windows {
        if path.len() < 3
            || !path.as_bytes()[0].is_ascii_alphabetic()
            || !path[1..].starts_with(":/")
        {
            return Err(error("请选择有效的磁盘路径。"));
        }
        &path[3..]
    } else {
        path.strip_prefix('/')
            .ok_or_else(|| error("需要绝对路径。"))?
    };
    if (relative.is_empty() && allow_root)
        || (path.len() <= 8192 && relative.split('/').all(|s| valid_name(s, windows)))
    {
        Ok(())
    } else {
        Err(error("无效路径或不允许对根目录执行该操作。"))
    }
}

fn parent(path: &str) -> &str {
    let index = path.rfind('/').unwrap_or(0);
    if index == 0 || (index == 2 && path.as_bytes()[1] == b':') {
        &path[..index + 1]
    } else {
        &path[..index]
    }
}

fn join(dir: &str, name: &str) -> String {
    format!("{}/{}", dir.trim_end_matches('/'), name)
}

impl Request {
    pub fn validate(&self, windows: bool) -> io::Result<()> {
        use Operation::*;
        if !(self.op == List && windows && self.path.is_empty()) {
            check_path(&self.path, windows, self.op == List)?;
        }
        if matches!(self.op, Copy | Move | Rename) {
            check_path(&self.destination, windows, false)?;
            if self.op == Rename && parent(&self.path) != parent(&self.destination) {
                return Err(error("重命名不能更改父目录。"));
            }
        }
        if matches!(self.op, Write | Commit | Cancel)
            && (self.transfer.len() != 32 || !self.transfer.bytes().all(|v| v.is_ascii_hexdigit()))
        {
            return Err(error("传输标识无效。"));
        }
        if self.data.len() > CHUNK.div_ceil(3) * 4 || self.offset > i64::MAX as u64 {
            return Err(error("文件分块超出限制。"));
        }
        if !self.sort_by.is_empty()
            && !matches!(
                self.sort_by.as_str(),
                "name" | "kind" | "size" | "modified"
            )
        {
            return Err(error("不支持的排序字段。"));
        }
        if self.query.len() > 256 {
            return Err(error("筛选关键词过长。"));
        }
        Ok(())
    }
}

pub async fn native(request: &Request) -> io::Result<Value> {
    request.validate(cfg!(windows))?;
    Store::Native.execute(request).await
}

pub struct RemoteSession(sftp::Client);

impl RemoteSession {
    /// Start SFTP v3 on a dedicated, already authenticated SSH subsystem channel.
    pub async fn from_stream(
        stream: impl tokio::io::AsyncRead + tokio::io::AsyncWrite + Send + Unpin + 'static,
    ) -> io::Result<Self> {
        let (reader, writer) = tokio::io::split(stream);
        Ok(Self(sftp::Client::start(None, writer, reader).await?))
    }

    pub async fn open(command: Command) -> io::Result<Self> {
        Ok(Self(sftp::Client::open(command).await?))
    }

    pub fn is_alive(&mut self) -> bool {
        self.0.is_alive()
    }

    pub async fn execute(&mut self, request: &Request) -> io::Result<Value> {
        request.validate(false)?;
        Store::Remote(&mut self.0).execute(request).await
    }
}

pub async fn remote(command: Command, request: &Request) -> io::Result<Value> {
    let mut session = RemoteSession::open(command).await?;
    session.execute(request).await
}

enum Store<'a> {
    Native,
    Remote(&'a mut sftp::Client),
}

impl Store<'_> {
    async fn stat(&mut self, path: &str) -> io::Result<Entry> {
        match self {
            Self::Native => local::stat(path).await,
            Self::Remote(s) => s.stat(path).await,
        }
    }

    async fn list(&mut self, path: &str) -> io::Result<Vec<Entry>> {
        match self {
            Self::Native => local::list(path).await,
            Self::Remote(s) => s.list(path).await,
        }
    }

    async fn mkdir(&mut self, path: &str) -> io::Result<()> {
        match self {
            Self::Native => tokio::fs::create_dir(path).await,
            Self::Remote(s) => s.mkdir(path).await,
        }
    }

    async fn absent(&mut self, path: &str) -> io::Result<()> {
        match self.stat(path).await {
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
            Ok(_) => Err(error("目标已存在，请更换名称。")),
        }
    }

    async fn file(&mut self, path: &str, version: Option<&Version>) -> io::Result<Entry> {
        let info = self.stat(path).await?;
        if info.kind != "file" {
            return Err(error("只支持普通文件。"));
        }
        if version.is_some_and(|v| v.size != info.size || v.modified != info.modified) {
            return Err(error("远程文件已更改，请重新打开。"));
        }
        Ok(info)
    }

    async fn rename(&mut self, from: &str, to: &str, replace: bool) -> io::Result<()> {
        match self {
            Self::Native => local::rename(from, to, replace).await,
            Self::Remote(s) => s.rename(from, to, replace).await,
        }
    }

    async fn remove(&mut self, path: &str, dir: bool) -> io::Result<()> {
        match self {
            Self::Native if dir => tokio::fs::remove_dir(path).await,
            Self::Native => local::remove_file(path).await,
            Self::Remote(s) => s.remove(path, dir).await,
        }
    }

    async fn read(&mut self, path: &str, offset: u64, length: usize) -> io::Result<Vec<u8>> {
        match self {
            Self::Native => local::read(path, offset, length).await,
            Self::Remote(s) => s.read(path, offset, length).await,
        }
    }

    async fn write(&mut self, path: &str, offset: u64, bytes: &[u8]) -> io::Result<()> {
        if offset != 0 && self.file(path, None).await?.size != offset {
            return Err(error("文件分块顺序错误。"));
        }
        match self {
            Self::Native => local::write(path, offset, bytes).await,
            Self::Remote(s) => s.write(path, offset, bytes).await,
        }
    }

    async fn set_mode(&mut self, path: &str, mode: u32) -> io::Result<()> {
        match self {
            Self::Native => local::set_mode(path, mode).await,
            Self::Remote(s) => s.set_mode(path, mode).await,
        }
    }

    async fn check_destination(&mut self, path: &str, destination: &str) -> io::Result<()> {
        self.absent(destination).await?;
        if self.stat(path).await?.kind != "dir" {
            return Ok(());
        }
        let (source, dest_dir) = match self {
            Self::Native => (
                local::canonical(path).await?,
                local::canonical(parent(destination)).await?,
            ),
            Self::Remote(s) => (
                s.canonical(path).await?,
                s.canonical(parent(destination)).await?,
            ),
        };
        if dest_dir == source || dest_dir.starts_with(&(source + "/")) {
            return Err(error("不能将文件夹复制或移动到自身内部。"));
        }
        Ok(())
    }

    async fn copy_tree(&mut self, path: &str, destination: &str, moving: bool) -> io::Result<()> {
        let mut todo = vec![(path.to_owned(), destination.to_owned())];
        let mut copied = Vec::new();
        while let Some((src, dst)) = todo.pop() {
            let item = self.stat(&src).await?;
            match item.kind {
                "dir" => {
                    let children = self.list(&src).await?;
                    self.mkdir(&dst).await?;
                    for entry in children {
                        todo.push((join(&src, &entry.name), join(&dst, &entry.name)));
                    }
                }
                "file" => {
                    let mut offset = 0;
                    loop {
                        let len = (item.size - offset).min(CHUNK as u64) as usize;
                        let bytes = self.read(&src, offset, len).await?;
                        self.write(&dst, offset, &bytes).await?;
                        offset += len as u64;
                        if offset == item.size {
                            break;
                        }
                    }
                    self.set_mode(&dst, item.mode).await?;
                    let version = Version {
                        size: item.size,
                        modified: item.modified,
                    };
                    self.file(&src, Some(&version)).await?;
                    if self.file(&dst, None).await?.size != item.size {
                        return Err(error("复制不完整，源文件已保留。"));
                    }
                }
                _ => return Err(error("无法复制符号链接或特殊文件。")),
            }
            if moving {
                copied.push((src, dst, item));
            }
        }
        // A cross-volume move must never recursively delete a fresh listing.
        // Unseen children prevent rmdir, and changed files stay on the source.
        for (src, dst, item) in copied.into_iter().rev() {
            if item.kind == "dir" {
                self.remove(&src, true).await?;
            } else {
                let version = Version {
                    size: item.size,
                    modified: item.modified,
                };
                self.file(&src, Some(&version)).await?;
                if self.file(&dst, None).await?.size != item.size {
                    return Err(error("目标文件已更改，移动已中止。"));
                }
                self.remove(&src, false).await?;
            }
        }
        Ok(())
    }

    async fn delete_tree(&mut self, path: &str) -> io::Result<()> {
        let mut todo = vec![(path.to_owned(), false)];
        while let Some((src, visited)) = todo.pop() {
            if visited {
                self.remove(&src, true).await?;
            } else if self.stat(&src).await?.kind == "dir" {
                let children = self.list(&src).await?;
                todo.push((src.clone(), true));
                for entry in children {
                    todo.push((join(&src, &entry.name), false));
                }
            } else {
                self.remove(&src, false).await?;
            }
        }
        Ok(())
    }

    async fn execute(&mut self, req: &Request) -> io::Result<Value> {
        use Operation::*;
        let path = req.path.as_str();
        let dst = req.destination.as_str();
        match req.op {
            List => {
                let mut entries = self.list(path).await?;
                let filter = req.query.trim().to_lowercase();
                if !filter.is_empty() {
                    entries.retain(|item| item.name.to_lowercase().contains(&filter));
                }
                let sort_by = req.sort_by.as_str();
                let desc = req.sort_desc;
                entries.sort_unstable_by(|a, b| {
                    let a_folder = !matches!(a.kind, "dir" | "drive");
                    let b_folder = !matches!(b.kind, "dir" | "drive");
                    let group = a_folder.cmp(&b_folder);
                    if group != std::cmp::Ordering::Equal {
                        return group;
                    }
                    let primary = match sort_by {
                        "size" => a.size.cmp(&b.size),
                        "modified" => a.modified.cmp(&b.modified),
                        "kind" => a.kind.cmp(b.kind),
                        _ => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
                    };
                    let primary = if desc { primary.reverse() } else { primary };
                    if primary != std::cmp::Ordering::Equal {
                        return primary;
                    }
                    a.name
                        .to_lowercase()
                        .cmp(&b.name.to_lowercase())
                        .then_with(|| a.name.cmp(&b.name))
                });
                let offset = usize::try_from(req.offset)
                    .unwrap_or(usize::MAX)
                    .min(entries.len());
                let end = (offset + PAGE).min(entries.len());
                return Ok(json!({"entries": &entries[offset..end], "total": entries.len()}));
            }
            Read => {
                let file = self.file(path, req.expected.as_ref()).await?;
                let remaining = file
                    .size
                    .checked_sub(req.offset)
                    .ok_or_else(|| error("下载位置无效。"))?;
                let bytes = self
                    .read(path, req.offset, remaining.min(CHUNK as u64) as usize)
                    .await?;
                return Ok(
                    json!({"data": STANDARD.encode(bytes), "size": file.size, "modified": file.modified}),
                );
            }
            Write | Commit | Cancel => {
                let temp = join(parent(path), &format!(".gh-{}.part", req.transfer));
                if temp == path {
                    return Err(error("文件名冲突。"));
                }
                match req.op {
                    Write => {
                        if req.offset == 0 && req.expected.is_none() && !req.overwrite {
                            self.absent(path).await?;
                        }
                        let bytes = STANDARD
                            .decode(&req.data)
                            .map_err(|_| error("上传数据编码无效。"))?;
                        if bytes.len() > CHUNK {
                            return Err(error("分块过大。"));
                        }
                        self.write(&temp, req.offset, &bytes).await?;
                    }
                    Commit => {
                        if self.file(&temp, None).await?.size != req.offset {
                            return Err(error("上传不完整。"));
                        }
                        let existing_mode = if let Some(version) = &req.expected {
                            Some(self.file(path, Some(version)).await?.mode)
                        } else if req.overwrite {
                            match self.stat(path).await {
                                Ok(old) => {
                                    if old.kind != "file" {
                                        return Err(error("无法覆盖文件夹或特殊文件。"));
                                    }
                                    Some(old.mode)
                                }
                                Err(e) if e.kind() == ErrorKind::NotFound => None,
                                Err(e) => return Err(e),
                            }
                        } else {
                            self.absent(path).await?;
                            None
                        };
                        let replace = req.expected.is_some() || existing_mode.is_some();
                        let windows_native = matches!(self, Self::Native) && cfg!(windows);
                        if let Some(mode) = existing_mode {
                            if !windows_native {
                                self.set_mode(&temp, mode).await?;
                            }
                        }
                        self.rename(&temp, path, replace).await?;
                        if let Some(mode) = existing_mode {
                            if windows_native && mode != 0 {
                                let _ = self.set_mode(path, mode).await;
                            }
                        }
                        let committed = self.stat(path).await?;
                        return Ok(json!({
                            "size": committed.size,
                            "modified": committed.modified,
                        }));
                    }
                    _ => match self.remove(&temp, false).await {
                        Ok(()) => {}
                        Err(e) if e.kind() == ErrorKind::NotFound => {}
                        Err(e) => return Err(e),
                    },
                }
            }
            Mkdir => self.mkdir(path).await?,
            Delete => self.delete_tree(path).await?,
            Copy | Move | Rename => {
                self.check_destination(path, dst).await?;
                if req.op == Copy {
                    self.copy_tree(path, dst, false).await?;
                } else if let Err(e) = self.rename(path, dst, false).await {
                    if req.op != Move
                        || !matches!(self, Self::Native)
                        || e.raw_os_error() != Some(if cfg!(windows) { 17 } else { 18 })
                    {
                        return Err(e);
                    }
                    self.copy_tree(path, dst, true).await?;
                }
            }
        }
        Ok(json!({}))
    }
}
