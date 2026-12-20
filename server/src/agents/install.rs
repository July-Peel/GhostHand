//! 分平台安装包白名单、PE/ELF/APK/ZIP 格式校验、独有临时文件原子发布与 Range 流式下载实现（对齐 E01/E02）。

use std::fs;
use std::io::Write;
use std::path::Path;

use axum::body::Body;
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use gh_protocol::{new_id, sha256_hex};
use tokio::io::{AsyncReadExt, AsyncSeekExt};

use crate::agents::install_models::{
    InstallError, InstallFileRule, InstallFileValidator, InstallManifestEntry, InstallPlatform,
};

/// 单个平台安装包最大允许字节数（256 MiB，与 Go `Max*InstallerFileSize` 一致）。
pub const MAX_INSTALLER_FILE_SIZE: usize = 256 << 20;

/// 编译期嵌入的 Windows PowerShell 安装引导脚本模板。
pub const WINDOWS_INSTALL_PS1_TEMPLATE: &str =
    include_str!("../../templates/install_windows.ps1");

/// 编译期嵌入的 Linux Shell 安装引导脚本模板。
pub const LINUX_INSTALL_SH_TEMPLATE: &str = include_str!("../../templates/install_linux.sh");

/// 返回指定平台的规范安装包白名单规则表（固定顺序，禁止扩展名猜测替代内容校验）。
pub fn platform_install_rules(platform: InstallPlatform) -> &'static [InstallFileRule] {
    match platform {
        InstallPlatform::Windows => &[
            InstallFileRule {
                name: "GhostHand.Helper.exe",
                required: true,
                mime_type: "application/octet-stream",
                validator: InstallFileValidator::WindowsAmd64Pe,
            },
            InstallFileRule {
                name: "ghosthand-core.exe",
                required: true,
                mime_type: "application/octet-stream",
                validator: InstallFileValidator::WindowsAmd64Pe,
            },
            InstallFileRule {
                name: "ghosthand-launcher.exe",
                required: true,
                mime_type: "application/octet-stream",
                validator: InstallFileValidator::WindowsAmd64Pe,
            },
        ],
        InstallPlatform::Linux => &[InstallFileRule {
            name: "ghosthand-core",
            required: true,
            mime_type: "application/octet-stream",
            validator: InstallFileValidator::LinuxElf64Any,
        }],
        InstallPlatform::Android => &[
            InstallFileRule {
                name: "ghosthand-core",
                required: true,
                mime_type: "application/octet-stream",
                validator: InstallFileValidator::AndroidElf64Arm64,
            },
            InstallFileRule {
                name: "GhostHand.apk",
                required: true,
                mime_type: "application/vnd.android.package-archive",
                validator: InstallFileValidator::AndroidApk,
            },
            InstallFileRule {
                name: "ghosthand-module.zip",
                required: false,
                mime_type: "application/zip",
                validator: InstallFileValidator::AndroidModuleZip,
            },
        ],
    }
}

/// 按平台与文件名查找白名单规则，拒绝未知名称或含路径穿越字符的输入。
pub fn lookup_install_rule(
    platform: InstallPlatform,
    name: &str,
) -> Result<&'static InstallFileRule, InstallError> {
    if name.contains(['/', '\\', '\0']) || name == "." || name == ".." {
        return Err(InstallError::UnknownFile(name.to_owned()));
    }
    platform_install_rules(platform)
        .iter()
        .find(|rule| rule.name == name)
        .ok_or_else(|| InstallError::UnknownFile(name.to_owned()))
}

/// 校验 Windows AMD64 PE32+ 可执行文件头（拒绝 DLL、非 64 位或损坏文件）。
pub fn validate_windows_amd64_pe(bytes: &[u8]) -> Result<(), InstallError> {
    if bytes.len() < 0x100 || &bytes[0..2] != b"MZ" {
        return Err(InstallError::InvalidFormat("不是有效的 Windows PE 可执行文件"));
    }
    let pe_off = u32::from_le_bytes(bytes[0x3c..0x40].try_into().unwrap()) as usize;
    if pe_off + 26 > bytes.len() || &bytes[pe_off..pe_off + 4] != b"PE\0\0" {
        return Err(InstallError::InvalidFormat("缺少合法的 PE 文件头"));
    }
    let machine = u16::from_le_bytes(bytes[pe_off + 4..pe_off + 6].try_into().unwrap());
    let characteristics = u16::from_le_bytes(bytes[pe_off + 22..pe_off + 24].try_into().unwrap());
    let opt_magic = u16::from_le_bytes(bytes[pe_off + 24..pe_off + 26].try_into().unwrap());
    const IMAGE_FILE_MACHINE_AMD64: u16 = 0x8664;
    const IMAGE_FILE_EXECUTABLE_IMAGE: u16 = 0x0002;
    const IMAGE_FILE_DLL: u16 = 0x2000;
    const PE32_PLUS_MAGIC: u16 = 0x020b;
    if machine != IMAGE_FILE_MACHINE_AMD64
        || opt_magic != PE32_PLUS_MAGIC
        || (characteristics & IMAGE_FILE_EXECUTABLE_IMAGE) == 0
        || (characteristics & IMAGE_FILE_DLL) != 0
    {
        return Err(InstallError::InvalidFormat(
            "仅接受 64 位 AMD64 可执行 EXE（不允许 DLL 或 32 位程序）",
        ));
    }
    Ok(())
}

/// 校验 64 位 Linux/Android ELF 可执行文件头并返回识别到的架构名称（`amd64` 或 `arm64`）。
pub fn validate_linux_elf64(bytes: &[u8]) -> Result<&'static str, InstallError> {
    if bytes.len() < 64 || &bytes[0..4] != b"\x7fELF" {
        return Err(InstallError::InvalidFormat("不是有效的 ELF 可执行文件"));
    }
    if bytes[4] != 2 || bytes[5] != 1 {
        return Err(InstallError::InvalidFormat("仅支持 64 位小端 ELF 文件"));
    }
    let e_type = u16::from_le_bytes(bytes[16..18].try_into().unwrap());
    let e_machine = u16::from_le_bytes(bytes[18..20].try_into().unwrap());
    if e_type != 2 && e_type != 3 {
        return Err(InstallError::InvalidFormat("ELF 类型必须为可执行程序或 PIE"));
    }
    match e_machine {
        62 => Ok("amd64"),
        183 => Ok("arm64"),
        _ => Err(InstallError::InvalidFormat("ELF 架构仅支持 amd64 或 arm64")),
    }
}

/// 解析 ZIP 中央目录并检查是否包含指定名称的非空普通条目（防止 APK 与模块 ZIP 互换或上传损坏包）。
pub fn validate_zip_contains_nonempty_entry(
    bytes: &[u8],
    required_entry: &str,
) -> Result<(), InstallError> {
    if bytes.len() < 22 || !bytes.starts_with(b"PK\x03\x04") {
        return Err(InstallError::InvalidFormat("不是有效的 ZIP/APK 归档文件"));
    }
    let search_start = bytes.len().saturating_sub(65_557);
    let mut eocd_pos = None;
    for pos in (search_start..=bytes.len() - 22).rev() {
        if &bytes[pos..pos + 4] == b"PK\x05\x06" {
            eocd_pos = Some(pos);
            break;
        }
    }
    let Some(eocd) = eocd_pos else {
        return Err(InstallError::InvalidFormat("归档缺少 ZIP 中央目录尾记录"));
    };
    let cd_size = u32::from_le_bytes(bytes[eocd + 12..eocd + 16].try_into().unwrap()) as usize;
    let cd_offset = u32::from_le_bytes(bytes[eocd + 16..eocd + 20].try_into().unwrap()) as usize;
    if cd_offset.saturating_add(cd_size) > eocd {
        return Err(InstallError::InvalidFormat("ZIP 中央目录偏移越界"));
    }
    let mut cursor = cd_offset;
    let cd_end = cd_offset + cd_size;
    while cursor + 46 <= cd_end {
        if &bytes[cursor..cursor + 4] != b"PK\x01\x02" {
            break;
        }
        let uncompressed =
            u32::from_le_bytes(bytes[cursor + 24..cursor + 28].try_into().unwrap());
        let name_len =
            u16::from_le_bytes(bytes[cursor + 28..cursor + 30].try_into().unwrap()) as usize;
        let extra_len =
            u16::from_le_bytes(bytes[cursor + 30..cursor + 32].try_into().unwrap()) as usize;
        let comment_len =
            u16::from_le_bytes(bytes[cursor + 32..cursor + 34].try_into().unwrap()) as usize;
        let name_start = cursor + 46;
        let name_end = name_start + name_len;
        if name_end > cd_end {
            break;
        }
        if let Ok(entry_name) = std::str::from_utf8(&bytes[name_start..name_end]) {
            if entry_name == required_entry && uncompressed > 0 {
                return Ok(());
            }
        }
        cursor = name_end + extra_len + comment_len;
    }
    Err(InstallError::InvalidFormat(
        "归档内缺少必须的清单文件（APK 需含 AndroidManifest.xml，模块需含 module.prop）",
    ))
}

/// 按规则校验上传的二进制内容是否符合平台与文件类型要求。
pub fn validate_installer_bytes(
    validator: InstallFileValidator,
    bytes: &[u8],
) -> Result<(), InstallError> {
    if bytes.is_empty() || bytes.len() > MAX_INSTALLER_FILE_SIZE {
        return Err(InstallError::PayloadTooLarge);
    }
    match validator {
        InstallFileValidator::WindowsAmd64Pe => validate_windows_amd64_pe(bytes),
        InstallFileValidator::LinuxElf64Any => {
            let _ = validate_linux_elf64(bytes)?;
            Ok(())
        }
        InstallFileValidator::AndroidElf64Arm64 => {
            let arch = validate_linux_elf64(bytes)?;
            if arch != "arm64" {
                return Err(InstallError::InvalidFormat(
                    "Android Core 必须为 ARM64 64 位 ELF 可执行文件",
                ));
            }
            Ok(())
        }
        InstallFileValidator::AndroidApk => {
            validate_zip_contains_nonempty_entry(bytes, "AndroidManifest.xml")
        }
        InstallFileValidator::AndroidModuleZip => {
            validate_zip_contains_nonempty_entry(bytes, "module.prop")
        }
    }
}

/// 校验格式并使用独有临时文件原子落盘安装包，避免同名并发覆盖或破坏现有可用版本。
pub fn save_platform_installer_file(
    platform: InstallPlatform,
    dir: &Path,
    name: &str,
    bytes: &[u8],
) -> Result<InstallManifestEntry, InstallError> {
    let rule = lookup_install_rule(platform, name)?;
    validate_installer_bytes(rule.validator, bytes)?;
    fs::create_dir_all(dir)?;

    let unique_tmp = dir.join(format!(".{name}.{}.tmp", new_id()));
    let target = dir.join(rule.name);
    let write_res = (|| -> std::io::Result<()> {
        let mut f = fs::File::create(&unique_tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&unique_tmp);
        return Err(InstallError::Io(err));
    }
    if let Err(err) = fs::rename(&unique_tmp, &target) {
        let _ = fs::remove_file(&unique_tmp);
        return Err(InstallError::Io(err));
    }

    Ok(InstallManifestEntry {
        name: rule.name.to_owned(),
        size: bytes.len() as u64,
        sha256: sha256_hex(bytes),
        present: true,
        required: rule.required,
    })
}

/// 按固定白名单顺序构建平台安装包清单，返回 `(条目列表, 必选件是否全部就绪)`。
pub fn build_platform_manifest(
    platform: InstallPlatform,
    dir: &Path,
) -> (Vec<InstallManifestEntry>, bool) {
    let rules = platform_install_rules(platform);
    let mut entries = Vec::with_capacity(rules.len());
    let mut all_required_present = true;
    for rule in rules {
        let path = dir.join(rule.name);
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.file_type().is_file() => match fs::read(&path) {
                Ok(data) => {
                    entries.push(InstallManifestEntry {
                        name: rule.name.to_owned(),
                        size: data.len() as u64,
                        sha256: sha256_hex(&data),
                        present: true,
                        required: rule.required,
                    });
                }
                Err(_) => {
                    if rule.required {
                        all_required_present = false;
                    }
                    entries.push(InstallManifestEntry {
                        name: rule.name.to_owned(),
                        size: 0,
                        sha256: String::new(),
                        present: false,
                        required: rule.required,
                    });
                }
            },
            _ => {
                if rule.required {
                    all_required_present = false;
                }
                entries.push(InstallManifestEntry {
                    name: rule.name.to_owned(),
                    size: 0,
                    sha256: String::new(),
                    present: false,
                    required: rule.required,
                });
            }
        }
    }
    (entries, all_required_present)
}

/// 解析 HTTP `Range: bytes=...` 请求头，返回合法单区间的闭区间 `(start, end)`。
pub fn parse_single_byte_range(header_val: &str, total: u64) -> Result<(u64, u64), InstallError> {
    if total == 0 {
        return Err(InstallError::RangeNotSatisfiable(0));
    }
    let spec = header_val
        .trim()
        .strip_prefix("bytes=")
        .ok_or(InstallError::RangeNotSatisfiable(total))?;
    if spec.contains(',') {
        return Err(InstallError::RangeNotSatisfiable(total));
    }
    let (start_s, end_s) = spec
        .split_once('-')
        .ok_or(InstallError::RangeNotSatisfiable(total))?;
    if start_s.is_empty() {
        let suffix: u64 = end_s
            .parse()
            .map_err(|_| InstallError::RangeNotSatisfiable(total))?;
        if suffix == 0 {
            return Err(InstallError::RangeNotSatisfiable(total));
        }
        let start = total.saturating_sub(suffix);
        return Ok((start, total - 1));
    }
    let start: u64 = start_s
        .parse()
        .map_err(|_| InstallError::RangeNotSatisfiable(total))?;
    if start >= total {
        return Err(InstallError::RangeNotSatisfiable(total));
    }
    let end = if end_s.is_empty() {
        total - 1
    } else {
        let raw_end: u64 = end_s
            .parse()
            .map_err(|_| InstallError::RangeNotSatisfiable(total))?;
        if raw_end < start {
            return Err(InstallError::RangeNotSatisfiable(total));
        }
        raw_end.min(total - 1)
    };
    Ok((start, end))
}

/// 使用异步文件句柄与字节范围切片分发安装包（支持 200 / 206 / 416、正确 MIME 与附件下载头，不阻塞 Tokio）。
pub async fn serve_installer_file(
    platform: InstallPlatform,
    dir: &Path,
    name: &str,
    req_headers: &HeaderMap,
) -> Result<Response, InstallError> {
    let rule = lookup_install_rule(platform, name)?;
    let path = dir.join(rule.name);
    let meta = tokio::fs::symlink_metadata(&path)
        .await
        .map_err(|_| InstallError::NotFound)?;
    if !meta.file_type().is_file() {
        return Err(InstallError::NotFound);
    }
    let total = meta.len();

    let (status, start, len, content_range) = if let Some(range_hdr) = req_headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
    {
        match parse_single_byte_range(range_hdr, total) {
            Ok((s, e)) => (
                StatusCode::PARTIAL_CONTENT,
                s,
                e - s + 1,
                Some(format!("bytes {s}-{e}/{total}")),
            ),
            Err(InstallError::RangeNotSatisfiable(sz)) => {
                let mut resp = StatusCode::RANGE_NOT_SATISFIABLE.into_response();
                if let Ok(val) = HeaderValue::from_str(&format!("bytes */{sz}")) {
                    resp.headers_mut().insert(header::CONTENT_RANGE, val);
                }
                return Ok(resp);
            }
            Err(other) => return Err(other),
        }
    } else {
        (StatusCode::OK, 0, total, None)
    };

    let mut file = tokio::fs::File::open(&path)
        .await
        .map_err(|_| InstallError::NotFound)?;
    if start > 0 {
        file.seek(std::io::SeekFrom::Start(start)).await?;
    }
    let limited = file.take(len);
    let stream = tokio_util::io::ReaderStream::with_capacity(limited, 64 * 1024);
    let mut resp = (status, Body::from_stream(stream)).into_response();
    resp.headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(rule.mime_type));
    resp.headers_mut()
        .insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    if let Ok(val) = HeaderValue::from_str(&len.to_string()) {
        resp.headers_mut().insert(header::CONTENT_LENGTH, val);
    }
    if let Some(cr) = content_range {
        if let Ok(val) = HeaderValue::from_str(&cr) {
            resp.headers_mut().insert(header::CONTENT_RANGE, val);
        }
    }
    if let Ok(val) = HeaderValue::from_str(&format!("attachment; filename=\"{}\"", rule.name)) {
        resp.headers_mut().insert(header::CONTENT_DISPOSITION, val);
    }
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(resp)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 校验 ELF64、Windows PE32+ 与 Range 解析规则。
    #[test]
    fn installer_validators_and_range_parser_work() {
        let mut elf = vec![0u8; 64];
        elf[0..4].copy_from_slice(b"\x7fELF");
        elf[4] = 2;
        elf[5] = 1;
        elf[16..18].copy_from_slice(&3u16.to_le_bytes());
        elf[18..20].copy_from_slice(&183u16.to_le_bytes());
        assert_eq!(validate_linux_elf64(&elf).unwrap(), "arm64");
        assert!(validate_installer_bytes(InstallFileValidator::AndroidElf64Arm64, &elf).is_ok());
        assert!(validate_windows_amd64_pe(&elf).is_err());

        assert_eq!(parse_single_byte_range("bytes=0-9", 100).unwrap(), (0, 9));
        assert_eq!(parse_single_byte_range("bytes=90-", 100).unwrap(), (90, 99));
        assert_eq!(parse_single_byte_range("bytes=-10", 100).unwrap(), (90, 99));
        assert!(parse_single_byte_range("bytes=100-120", 100).is_err());
    }
}
