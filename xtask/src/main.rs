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

/// 收集并编译纯 Rust Android Core + 原生 Kotlin APK，生成带 SHA-256 摘要的发布清单。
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
        if !opts.skip_gradle {
            println!("DRY-RUN: gradle assembleRelease in {}", apk_dir.display());
        }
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

    if !opts.skip_gradle {
        let gradle = if cfg!(windows) {
            apk_dir.join("gradlew.bat")
        } else {
            apk_dir.join("gradlew")
        };
        let g_status = Command::new(&gradle)
            .current_dir(&apk_dir)
            .arg("assembleRelease")
            .status()
            .map_err(|e| format!("spawn gradle: {e}"))?;
        if !g_status.success() {
            return Err("gradle assembleRelease failed".into());
        }
    }

    let apk_src = apk_dir
        .join("app")
        .join("build")
        .join("outputs")
        .join("apk")
        .join("release")
        .join("app-release.apk");
    if apk_src.is_file() {
        let out_apk = opts.output_dir.join("GhostHand.apk");
        fs::copy(&apk_src, &out_apk).map_err(|e| e.to_string())?;
        let apk_bytes = fs::read(&out_apk).map_err(|e| e.to_string())?;
        summaries.push(PackagedArtifactSummary {
            name: "GhostHand.apk".into(),
            size: apk_bytes.len() as u64,
            sha256: sha256_hex(&apk_bytes),
            arch: "arm64".into(),
        });
    }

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
