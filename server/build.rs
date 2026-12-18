//! Embeds `../backend/web/dist/` into the Rust server binary when built.
//! Falls back cleanly to an empty asset map if `dist/` has not been built yet so
//! `cargo test` and `cargo build` succeed independently of Node/Vite.

use std::env;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

fn collect_files(root: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut items: Vec<_> = entries.flatten().collect();
    items.sort_by_key(|e| e.file_name());
    for entry in items {
        let path = entry.path();
        if path.is_dir() {
            collect_files(root, &path, out);
        } else if path.is_file() {
            if let Ok(rel) = path.strip_prefix(root) {
                let rel_slash = rel.to_string_lossy().replace('\\', "/");
                out.push((rel_slash, path));
            }
        }
    }
}

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let dist_dir = manifest_dir.join("../backend/web/dist");
    println!("cargo:rerun-if-changed=../backend/web/dist");

    let mut files = Vec::new();
    if dist_dir.is_dir() {
        collect_files(&dist_dir, &dist_dir, &mut files);
    }
    // 发布构建设置 GH_REQUIRE_WEB_DIST=1 时，缺失 index.html 立即报错，防止发布空页面产物（C2 修复）。
    println!("cargo:rerun-if-env-changed=GH_REQUIRE_WEB_DIST");
    if env::var("GH_REQUIRE_WEB_DIST").ok().as_deref() == Some("1")
        && !files.iter().any(|(rel, _)| rel == "index.html")
    {
        panic!(
            "GH_REQUIRE_WEB_DIST=1 requires built frontend assets at {}",
            dist_dir.join("index.html").display()
        );
    }

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let dest = out_dir.join("embedded_web.rs");
    let mut f = File::create(&dest).expect("create embedded_web.rs");

    writeln!(f, "pub fn get_embedded_web(path: &str) -> Option<&'static [u8]> {{").unwrap();
    writeln!(f, "    match path {{").unwrap();
    for (rel, full) in &files {
        let canonical = full.canonicalize().unwrap_or_else(|_| full.clone());
        let escaped_rel = rel.escape_default();
        let slash = canonical.to_string_lossy().replace('\\', "/");
        let escaped_path = slash.strip_prefix("//?/").unwrap_or(&slash);
        writeln!(
            f,
            "        \"{escaped_rel}\" => Some(include_bytes!(\"{escaped_path}\")),"
        )
        .unwrap();
    }
    writeln!(f, "        _ => None,").unwrap();
    writeln!(f, "    }}").unwrap();
    writeln!(f, "}}").unwrap();
}
