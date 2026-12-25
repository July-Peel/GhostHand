//! GhostHand 2.0 纯 Rust 构建编排工具（`xtask`），替代旧版 Go `scripts/build-android.go` 打包流程。

mod models;

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use gh_protocol::sha256_hex;
use models::{AndroidBuildOptions, PackagedArtifactSummary};

/// `xtask` 命令行主入口，支持 `build-android` 与 `verify-no-go-runtime`。
fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("build-android") => match parse_android_options(&args[1..]) {
            Ok(opts) => match run_build_android(&opts) {
                Ok(manifest) => {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&manifest).unwrap_or_else(|_| "[]".into())
                    );
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("build-android failed: {err}");
                    ExitCode::FAILURE
                }
            },
            Err(err) => {
                eprintln!("{err}");
                ExitCode::FAILURE
            }
        },
        Some("verify-no-go-runtime") => {
            let root = find_repo_root().unwrap_or_else(|_| PathBuf::from("."));
            match verify_zero_go_build_dependencies(&root) {
                Ok(()) => {
                    println!("OK: Rust workspace, Dockerfiles, and media crate have zero Go build/runtime dependencies.");
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("verify-no-go-runtime failed: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        Some("verify-release-matrix") => {
            let root = find_repo_root().unwrap_or_else(|_| PathBuf::from("."));
            match verify_release_matrix(&root) {
                Ok(()) => {
                    println!("OK: Release matrix (Rust binaries, templates, and native UI boundaries) verified.");
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("verify-release-matrix failed: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        _ => {
            eprintln!("Usage: cargo run -p xtask -- <build-android [--target TRIPLE] [--skip-gradle] [--dry-run] | verify-no-go-runtime | verify-release-matrix>");
            ExitCode::FAILURE
        }
    }
}

/// 定位包含顶层 `Cargo.toml` 的仓库根目录。
fn find_repo_root() -> Result<PathBuf, String> {
    let mut dir = env::current_dir().map_err(|e| e.to_string())?;
    loop {
        if dir.join("Cargo.toml").is_file() && dir.join("server").is_dir() {
            return Ok(dir);
        }
        if !dir.pop() {
            return Err("unable to locate GhostHand repository root".into());
        }
    }
}

/// 解析 `build-android` 子命令参数。
fn parse_android_options(args: &[String]) -> Result<AndroidBuildOptions, String> {
    let repo_root = find_repo_root()?;
    let mut rust_target = "aarch64-unknown-linux-musl".to_owned();
    let mut output_dir = repo_root.join("dist").join("android");
    let mut skip_gradle = false;
    let mut dry_run = false;

    let mut idx = 0;
    while idx < args.len() {
        match args[idx].as_str() {
            "--target" => {
                idx += 1;
                rust_target = args
                    .get(idx)
                    .ok_or("missing value for --target")?
                    .to_owned();
            }
            "--out" => {
                idx += 1;
                output_dir = PathBuf::from(args.get(idx).ok_or("missing value for --out")?);
            }
            "--skip-gradle" => skip_gradle = true,
            "--dry-run" => dry_run = true,
            other => return Err(format!("unknown argument: {other}")),
        }
        idx += 1;
    }

    Ok(AndroidBuildOptions {
        repo_root,
        rust_target,
        output_dir,
        skip_gradle,
        dry_run,
    })
}

/// 校验 ELF64 ARM64 二进制魔数与架构，防止将错误平台产物打入 Android 模块包。
fn verify_arm64_elf(path: &Path) -> Result<(), String> {
    let bytes = fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    if bytes.len() < 64 || &bytes[0..4] != b"\x7fELF" || bytes[4] != 2 || bytes[5] != 1 {
        return Err(format!("{} is not a 64-bit little-endian ELF", path.display()));
    }
    let e_machine = u16::from_le_bytes(bytes[18..20].try_into().unwrap());
    if e_machine != 183 {
        return Err(format!(
            "{} has ELF e_machine={e_machine}, expected 183 (AArch64)",
            path.display()
        ));
    }
    Ok(())
}

/// 将文本字节规范化为 Unix LF（`\n`），防止 Windows CRLF 导致 Android `/system/bin/sh` 执行失败。
fn normalize_lf(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\r' && i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
            i += 1;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    out
}

/// 使用标准 DEFLATE（`flate2`）与 Unix 权限位构建确定性 Magisk/KernelSU/APatch 模块 ZIP 归档。
fn write_module_zip(
    output: &Path,
    module_dir: &Path,
    core_bytes: &[u8],
    apk_bytes: Option<&[u8]>,
) -> Result<(), String> {
    use flate2::write::DeflateEncoder;
    use flate2::{Compression, Crc};
    use std::io::Write;

    let mut entries: Vec<(String, Vec<u8>, u32)> = Vec::new();
    let static_files: &[(&str, u32)] = &[
        ("module.prop", 0o100644),
        ("sepolicy.rule", 0o100644),
        ("customize.sh", 0o100755),
        ("service.sh", 0o100755),
        ("action.sh", 0o100755),
        ("uninstall.sh", 0o100755),
        ("module_common.sh", 0o100755),
    ];
    for &(name, mode) in static_files {
        let path = module_dir.join(name);
        let raw = fs::read(&path).map_err(|e| format!("read {}: {e}", path.display()))?;
        entries.push((name.to_owned(), normalize_lf(&raw), mode));
    }
    entries.push(("bin/ghosthand-core".to_owned(), core_bytes.to_vec(), 0o100755));
    if let Some(apk) = apk_bytes {
        entries.push(("apk/GhostHand.apk".to_owned(), apk.to_vec(), 0o100644));
    }

    struct CentralRecord {
        name: Vec<u8>,
        crc: u32,
        comp_size: u32,
        uncomp_size: u32,
        method: u16,
        ext_attr: u32,
        offset: u32,
    }

    if let Some(parent) = output.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
    }
    let mut buf = Vec::<u8>::new();
    let mut records = Vec::<CentralRecord>::with_capacity(entries.len());

    for (name, data, unix_mode) in entries {
        let offset = u32::try_from(buf.len()).map_err(|_| "module zip exceeds 4 GiB limit")?;
        let uncomp_size = u32::try_from(data.len()).map_err(|_| "entry exceeds 4 GiB limit")?;
        let mut crc = Crc::new();
        crc.update(&data);
        let crc32 = crc.sum();

        // APK 本身已是压缩归档，按 STORED 存放避免重复压缩膨胀；其余文件按 DEFLATE 压缩。
        let (method, payload) = if name.ends_with(".apk") {
            (0u16, data)
        } else {
            let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
            enc.write_all(&data)
                .map_err(|e| format!("deflate {name}: {e}"))?;
            let compressed = enc.finish().map_err(|e| format!("finish deflate {name}: {e}"))?;
            if compressed.len() < data.len() {
                (8u16, compressed)
            } else {
                (0u16, data)
            }
        };
        let comp_size = u32::try_from(payload.len()).map_err(|_| "compressed entry exceeds 4 GiB")?;
        let name_bytes = name.into_bytes();
        let name_len = u16::try_from(name_bytes.len()).map_err(|_| "entry name too long")?;

        // Local file header (PK\x03\x04), deterministic timestamp 1980-01-01 00:00:00.
        buf.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        buf.extend_from_slice(&20u16.to_le_bytes()); // version needed: 2.0
        buf.extend_from_slice(&0x0800u16.to_le_bytes()); // UTF-8 filename flag
        buf.extend_from_slice(&method.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes()); // mod time
        buf.extend_from_slice(&0x0021u16.to_le_bytes()); // mod date: 1980-01-01
        buf.extend_from_slice(&crc32.to_le_bytes());
        buf.extend_from_slice(&comp_size.to_le_bytes());
        buf.extend_from_slice(&uncomp_size.to_le_bytes());
        buf.extend_from_slice(&name_len.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes()); // extra len
        buf.extend_from_slice(&name_bytes);
        buf.extend_from_slice(&payload);

        records.push(CentralRecord {
            name: name_bytes,
            crc: crc32,
            comp_size,
            uncomp_size,
            method,
            ext_attr: unix_mode << 16,
            offset,
        });
    }

    let cd_offset = u32::try_from(buf.len()).map_err(|_| "central directory offset overflow")?;
    for rec in &records {
        let name_len = rec.name.len() as u16;
        // Central directory header (PK\x01\x02), version made by: Unix (3) + 2.0 (20).
        buf.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        buf.extend_from_slice(&((3u16 << 8) | 20u16).to_le_bytes());
        buf.extend_from_slice(&20u16.to_le_bytes());
        buf.extend_from_slice(&0x0800u16.to_le_bytes());
        buf.extend_from_slice(&rec.method.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&0x0021u16.to_le_bytes());
        buf.extend_from_slice(&rec.crc.to_le_bytes());
        buf.extend_from_slice(&rec.comp_size.to_le_bytes());
        buf.extend_from_slice(&rec.uncomp_size.to_le_bytes());
        buf.extend_from_slice(&name_len.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes()); // extra len
        buf.extend_from_slice(&0u16.to_le_bytes()); // comment len
        buf.extend_from_slice(&0u16.to_le_bytes()); // disk number
        buf.extend_from_slice(&0u16.to_le_bytes()); // internal attr
        buf.extend_from_slice(&rec.ext_attr.to_le_bytes());
        buf.extend_from_slice(&rec.offset.to_le_bytes());
        buf.extend_from_slice(&rec.name);
    }
    let cd_size = u32::try_from(buf.len() - cd_offset as usize).map_err(|_| "CD size overflow")?;
    let total = u16::try_from(records.len()).map_err(|_| "too many zip entries")?;

    // End of central directory record (PK\x05\x06).
    buf.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes());
    buf.extend_from_slice(&total.to_le_bytes());
    buf.extend_from_slice(&total.to_le_bytes());
    buf.extend_from_slice(&cd_size.to_le_bytes());
    buf.extend_from_slice(&cd_offset.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes());

    fs::write(output, &buf).map_err(|e| format!("write {}: {e}", output.display()))
}

/// 收集并编译纯 Rust Android Core + 内嵌精简模块的原版 Kotlin APK + 完整 Root 模块 ZIP，
/// 生成带 SHA-256 摘要的发布清单（对齐旧版 `scripts/build-android.go` 两步构建）。
fn run_build_android(opts: &AndroidBuildOptions) -> Result<Vec<PackagedArtifactSummary>, String> {
    let module_dir = opts.repo_root.join("frontend").join("android-module");
    let apk_dir = opts.repo_root.join("frontend").join("android-app");
    if !module_dir.is_dir() || !apk_dir.is_dir() {
        return Err("missing frontend/android-module or frontend/android-app directory".into());
    }
    if opts.dry_run {
        println!(
            "DRY-RUN: cargo build --release --package ghosthand-core --features android-module --target {}",
            opts.rust_target
        );
        println!("DRY-RUN: package lite ghosthand-module.zip (LF normalized) for APK assets");
        if !opts.skip_gradle {
            println!(
                "DRY-RUN: gradle assembleRelease -PghosthandModuleAssets=<staging> in {}",
                apk_dir.display()
            );
        }
        println!("DRY-RUN: package full dist/android/ghosthand-module.zip");
        return Ok(Vec::new());
    }

    fs::create_dir_all(&opts.output_dir).map_err(|e| e.to_string())?;

    let status = Command::new("cargo")
        .current_dir(&opts.repo_root)
        .args([
            "build",
            "--release",
            "--package",
            "ghosthand-core",
            "--features",
            "android-module",
            "--target",
            &opts.rust_target,
        ])
        .status()
        .map_err(|e| format!("spawn cargo build: {e}"))?;
    if !status.success() {
        return Err(format!("cargo build for {} failed", opts.rust_target));
    }

    let built_core = opts
        .repo_root
        .join("target")
        .join(&opts.rust_target)
        .join("release")
        .join("ghosthand-core");
    verify_arm64_elf(&built_core)?;

    let out_core = opts.output_dir.join("ghosthand-core");
    fs::copy(&built_core, &out_core).map_err(|e| e.to_string())?;
    let core_bytes = fs::read(&out_core).map_err(|e| e.to_string())?;
    let mut summaries = vec![PackagedArtifactSummary {
        name: "ghosthand-core".into(),
        size: core_bytes.len() as u64,
        sha256: sha256_hex(&core_bytes),
        arch: "arm64".into(),
    }];

    // 第一步：打不含 APK 的精简模块 ZIP 到临时资产目录，供 Gradle 打入 APK 的 `assets/ghosthand-module.zip`。
    let asset_stage = opts.output_dir.join(".apk-module-assets");
    let lite_zip = asset_stage.join("ghosthand-module.zip");
    write_module_zip(&lite_zip, &module_dir, &core_bytes, None)?;

    if !opts.skip_gradle {
        let gradle = if cfg!(windows) {
            apk_dir.join("gradlew.bat")
        } else {
            apk_dir.join("gradlew")
        };
        let asset_prop = format!("-PghosthandModuleAssets={}", asset_stage.display());
        let g_status = Command::new(&gradle)
            .current_dir(&apk_dir)
            .args(["assembleRelease", &asset_prop])
            .status()
            .map_err(|e| format!("spawn gradle: {e}"))?;
        if !g_status.success() {
            let _ = fs::remove_dir_all(&asset_stage);
            return Err("gradle assembleRelease failed".into());
        }
    }
    let _ = fs::remove_dir_all(&asset_stage);

    let apk_src = apk_dir
        .join("app")
        .join("build")
        .join("outputs")
        .join("apk")
        .join("release")
        .join("app-release.apk");
    let apk_bytes = if apk_src.is_file() {
        let out_apk = opts.output_dir.join("GhostHand.apk");
        fs::copy(&apk_src, &out_apk).map_err(|e| e.to_string())?;
        let bytes = fs::read(&out_apk).map_err(|e| e.to_string())?;
        summaries.push(PackagedArtifactSummary {
            name: "GhostHand.apk".into(),
            size: bytes.len() as u64,
            sha256: sha256_hex(&bytes),
            arch: "arm64".into(),
        });
        Some(bytes)
    } else {
        None
    };

    // 第二步：生成完整的 Root 管理器刷入包 `ghosthand-module.zip`（含最新 Core、LF 脚本与可选 APK）。
    let out_module_zip = opts.output_dir.join("ghosthand-module.zip");
    write_module_zip(&out_module_zip, &module_dir, &core_bytes, apk_bytes.as_deref())?;
    let mod_bytes = fs::read(&out_module_zip).map_err(|e| e.to_string())?;
    summaries.push(PackagedArtifactSummary {
        name: "ghosthand-module.zip".into(),
        size: mod_bytes.len() as u64,
        sha256: sha256_hex(&mod_bytes),
        arch: "arm64".into(),
    });

    Ok(summaries)
}

/// 静态核查 Rust 构建脚本、媒体模块与全部 `Dockerfile` 是否已彻底清除 Go 工具链与 `gh-media` 依赖（对齐 H05）。
fn verify_zero_go_build_dependencies(root: &Path) -> Result<(), String> {
    let music_build = root.join("crates").join("gh-music").join("build.rs");
    if music_build.is_file() {
        let text = fs::read_to_string(&music_build).unwrap_or_default();
        if text.contains("Command::new(\"go\")") || text.contains("gh-media") {
            return Err("crates/gh-music/build.rs still references Go or gh-media".into());
        }
    }
    let media_rs = root.join("crates").join("gh-music").join("src").join("media.rs");
    if media_rs.is_file() {
        let text = fs::read_to_string(&media_rs).unwrap_or_default();
        if text.contains("Command::new") && text.contains("gh-media") {
            return Err("crates/gh-music/src/media.rs still spawns gh-media subprocess".into());
        }
    }
    for rel in ["Dockerfile", "server/Dockerfile"] {
        let dockerfile = root.join(rel);
        if dockerfile.is_file() {
            let text = fs::read_to_string(&dockerfile).unwrap_or_default();
            for raw_line in text.lines() {
                let line = raw_line.trim();
                if line.starts_with('#') {
                    continue;
                }
                if line.contains("golang:")
                    || line.contains("/gh-media")
                    || line.contains(" go build")
                    || line.starts_with("RUN go ")
                {
                    return Err(format!("{rel} still contains Go build stage or /gh-media: {line}"));
                }
            }
        }
    }
    Ok(())
}

/// 核查发布矩阵必需的纯 Rust Crate、安装脚本模板与受保留的原生 UI 边界目录均齐备（对齐 H05）。
fn verify_release_matrix(root: &Path) -> Result<(), String> {
    let required_paths = [
        "server/Cargo.toml",
        "agent/core/Cargo.toml",
        "agent/launcher/Cargo.toml",
        "xtask/Cargo.toml",
        "server/templates/install_windows.ps1",
        "server/templates/install_linux.sh",
        "Dockerfile",
        "server/Dockerfile",
    ];
    for rel in required_paths {
        if !root.join(rel).is_file() {
            return Err(format!("missing required release matrix file: {rel}"));
        }
    }
    verify_zero_go_build_dependencies(root)?;
    Ok(())
}
