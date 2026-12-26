use super::{error, valid_name, Entry, MAX_ENTRIES};
use std::io;
use tokio::fs;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

#[cfg(windows)]
fn drives() -> io::Result<Vec<Entry>> {
    use windows_sys::Win32::Storage::FileSystem::GetLogicalDrives;
    // SAFETY: this Win32 query takes no pointers or arguments.
    let mask = unsafe { GetLogicalDrives() };
    if mask == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((0..26u8)
        .filter(|n| mask & (1u32 << *n) != 0)
        .map(|n| Entry {
            name: format!("{}:", char::from(b'A' + n)),
            kind: "drive",
            size: 0,
            modified: 0,
            mode: 0,
        })
        .collect())
}

fn entry(name: String, meta: std::fs::Metadata) -> Entry {
    #[cfg(unix)]
    let mode = std::os::unix::fs::PermissionsExt::mode(&meta.permissions());
    #[cfg(not(unix))]
    let mode = u32::from(meta.permissions().readonly());
    #[cfg(windows)]
    let reparse = std::os::windows::fs::MetadataExt::file_attributes(&meta) & 0x400 != 0;
    #[cfg(not(windows))]
    let reparse = false;
    let kind = if meta.is_symlink() || reparse {
        "link"
    } else if meta.is_dir() {
        "dir"
    } else if meta.is_file() {
        "file"
    } else {
        "other"
    };
    let modified = meta
        .modified()
        .ok()
        .and_then(|v| v.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |v| v.as_millis() as u64);
    Entry {
        name,
        kind,
        size: meta.len(),
        modified,
        mode,
    }
}

pub async fn stat(path: &str) -> io::Result<Entry> {
    Ok(entry(String::new(), fs::symlink_metadata(path).await?))
}

pub async fn canonical(path: &str) -> io::Result<String> {
    let path = fs::canonicalize(path)
        .await?
        .into_os_string()
        .into_string()
        .map_err(|_| error("路径编码无效。"))?;
    if cfg!(windows) {
        Ok(path.replace('\\', "/").to_lowercase())
    } else {
        Ok(path)
    }
}

pub async fn list(path: &str) -> io::Result<Vec<Entry>> {
    #[cfg(windows)]
    if path.is_empty() {
        return drives();
    }
    let path = path.to_owned();
    tokio::task::spawn_blocking(move || {
        let mut entries = Vec::new();
        for child in std::fs::read_dir(path)? {
            let child = child?;
            let Ok(name) = child.file_name().into_string() else {
                continue;
            };
            if !valid_name(&name, cfg!(windows)) {
                continue;
            }
            if entries.len() >= MAX_ENTRIES {
                return Err(error("目录项目过多。"));
            }
            let item = match std::fs::symlink_metadata(child.path()) {
                Ok(meta) => entry(name, meta),
                Err(_) => Entry {
                    name,
                    kind: "other",
                    size: 0,
                    modified: 0,
                    mode: 0,
                },
            };
            entries.push(item);
        }
        Ok(entries)
    })
    .await
    .map_err(|_| error("读取目录失败。"))?
}

pub async fn read(path: &str, offset: u64, length: usize) -> io::Result<Vec<u8>> {
    let mut file = fs::File::open(path).await?;
    file.seek(io::SeekFrom::Start(offset)).await?;
    let mut data = vec![0; length];
    file.read_exact(&mut data).await?;
    Ok(data)
}

pub async fn write(path: &str, offset: u64, data: &[u8]) -> io::Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(offset == 0);
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = options.open(path).await?;
    file.seek(io::SeekFrom::Start(offset)).await?;
    file.write_all(data).await?;
    file.flush().await
}

pub async fn set_mode(path: &str, mode: u32) -> io::Result<()> {
    #[cfg(unix)]
    let permissions: std::fs::Permissions =
        std::os::unix::fs::PermissionsExt::from_mode(mode & 0o777);
    #[cfg(not(unix))]
    let permissions = {
        let mut p = fs::metadata(path).await?.permissions();
        p.set_readonly(mode != 0);
        p
    };
    fs::set_permissions(path, permissions).await
}

pub async fn remove_file(path: &str) -> io::Result<()> {
    match fs::remove_file(path).await {
        Ok(()) => Ok(()),
        #[cfg(windows)]
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            if let Ok(meta) = fs::symlink_metadata(path).await {
                let mut perms = meta.permissions();
                if perms.readonly() {
                    perms.set_readonly(false);
                    let _ = fs::set_permissions(path, perms).await;
                    return fs::remove_file(path).await;
                }
            }
            Err(e)
        }
        Err(e) => Err(e),
    }
}

pub async fn rename(from: &str, to: &str, replace: bool) -> io::Result<()> {
    if replace {
        match fs::rename(from, to).await {
            Ok(()) => return Ok(()),
            #[cfg(windows)]
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                if let Ok(meta) = fs::symlink_metadata(to).await {
                    let mut perms = meta.permissions();
                    if perms.readonly() {
                        perms.set_readonly(false);
                        if fs::set_permissions(to, perms.clone()).await.is_ok() {
                            match fs::rename(from, to).await {
                                Ok(()) => return Ok(()),
                                Err(err) => {
                                    perms.set_readonly(true);
                                    let _ = fs::set_permissions(to, perms).await;
                                    return Err(err);
                                }
                            }
                        }
                    }
                }
                return Err(e);
            }
            Err(e) => return Err(e),
        }
    }
    // Let the filesystem arbitrate competing uploads to the same name.
    let (from, to) = (from.to_owned(), to.to_owned());
    tokio::task::spawn_blocking(move || rename_new(&from, &to))
        .await
        .map_err(|_| error("移动文件失败。"))?
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn rename_new(from: &str, to: &str) -> io::Result<()> {
    use rustix::fs::{renameat_with, RenameFlags, CWD};
    renameat_with(CWD, from, CWD, to, RenameFlags::NOREPLACE).map_err(io::Error::from)
}

#[cfg(windows)]
fn rename_new(from: &str, to: &str) -> io::Result<()> {
    use windows_sys::Win32::Storage::FileSystem::MoveFileExW;
    let wide = |p: &str| {
        format!("\\\\?\\{}\0", p.replace('/', "\\"))
            .encode_utf16()
            .collect::<Vec<_>>()
    };
    let (src, dst) = (wide(from), wide(to));
    // SAFETY: validated absolute drive paths, NUL-terminated and live throughout the call.
    if unsafe { MoveFileExW(src.as_ptr(), dst.as_ptr(), 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(any(windows, target_os = "linux", target_os = "android")))]
fn rename_new(from: &str, to: &str) -> io::Result<()> {
    if std::fs::symlink_metadata(to).is_ok() {
        return Err(error("目标已存在。"));
    }
    std::fs::rename(from, to)
}
