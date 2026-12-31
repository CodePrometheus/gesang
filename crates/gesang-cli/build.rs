//! Embeds `apps/web/dist` into `gesang-cli` when present at compile time.

use std::{
    env,
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
};

use sha2::{Digest as _, Sha256};

fn main() {
    let manifest_dir = match env::var("CARGO_MANIFEST_DIR") {
        Ok(dir) => PathBuf::from(dir),
        Err(err) => panic!("CARGO_MANIFEST_DIR missing: {err}"),
    };
    let dist_dir = manifest_dir.join("../../apps/web/dist");
    println!("cargo:rerun-if-changed={}", dist_dir.display());

    let out_dir = match env::var("OUT_DIR") {
        Ok(dir) => PathBuf::from(dir),
        Err(err) => panic!("OUT_DIR missing: {err}"),
    };
    let out_file = out_dir.join("embedded_web.rs");

    let index_file = dist_dir.join("index.html");
    if !dist_dir.is_dir() || !index_file.is_file() {
        let stub = "\
/// Deterministic hash identifier for the embedded Web Console assets.\n\
pub const EMBEDDED_UI_BUILD_ID: &str = \"dev-unembedded\";\n\
/// Static assets embedded from `apps/web/dist` as `(url_path, content_type, bytes)`.\n\
pub static EMBEDDED_WEB_ASSETS: &[(&str, &str, &[u8])] = &[];\n";
        if let Err(err) = fs::write(&out_file, stub) {
            panic!("failed to write embedded_web.rs stub: {err}");
        }
        return;
    }

    let mut files = Vec::new();
    collect_files(&dist_dir, &dist_dir, &mut files);
    files.sort_by(|a, b| a.0.cmp(&b.0));

    let mut hasher = Sha256::new();
    let mut generated = String::new();
    let _ = writeln!(
        generated,
        "/// Static assets embedded from `apps/web/dist`."
    );
    let _ = writeln!(
        generated,
        "pub static EMBEDDED_WEB_ASSETS: &[(&str, &str, &[u8])] = &["
    );

    for (rel_url, abs_path) in &files {
        println!("cargo:rerun-if-changed={}", abs_path.display());
        let bytes = match fs::read(abs_path) {
            Ok(b) => b,
            Err(err) => panic!("failed to read {}: {err}", abs_path.display()),
        };
        hasher.update(rel_url.as_bytes());
        hasher.update([0u8]);
        hasher.update(&bytes);
        hasher.update([0u8]);

        let mime = mime_for_path(abs_path);
        let escaped_url = rel_url.replace('\\', "\\\\").replace('"', "\\\"");
        let escaped_path = abs_path
            .to_string_lossy()
            .replace('\\', "\\\\")
            .replace('"', "\\\"");
        let _ = writeln!(
            generated,
            "    (\"{escaped_url}\", \"{mime}\", include_bytes!(\"{escaped_path}\")),"
        );
    }

    let digest = hasher.finalize();
    let mut build_id = String::with_capacity(16);
    for byte in &digest[..8] {
        let _ = write!(build_id, "{byte:02x}");
    }

    let _ = writeln!(generated, "];");
    let _ = writeln!(
        generated,
        "/// Deterministic 16-hex-character build identifier for embedded Web Console assets."
    );
    let _ = writeln!(
        generated,
        "pub const EMBEDDED_UI_BUILD_ID: &str = \"{build_id}\";"
    );

    if let Err(err) = fs::write(&out_file, generated) {
        panic!("failed to write embedded_web.rs: {err}");
    }
}

fn collect_files(root: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) {
    let entries = match fs::read_dir(dir) {
        Ok(e) => e,
        Err(err) => panic!("failed to read dir {}: {err}", dir.display()),
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_files(root, &path, out);
        } else if path.is_file()
            && let Ok(rel) = path.strip_prefix(root)
        {
            let url = format!("/{}", rel.to_string_lossy().replace('\\', "/"));
            out.push((url, path));
        }
    }
}

fn mime_for_path(path: &Path) -> &'static str {
    match path.extension().and_then(|ext| ext.to_str()) {
        Some("html") => "text/html; charset=utf-8",
        Some("js" | "mjs") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json") => "application/json; charset=utf-8",
        Some("webmanifest") => "application/manifest+json; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("ico") => "image/x-icon",
        Some("woff2") => "font/woff2",
        Some("woff") => "font/woff",
        Some("txt") => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}
