use std::fs;
use std::path::{Path, PathBuf};

/// Generate a table of embedded frontend files from `html/dist` so Rust can
/// serve the Bun/Vite build without knowing its hashed asset names. Keeping the
/// bundle inside the binary preserves the single-file deployment model.
fn main() {
    println!("cargo:rerun-if-changed=html/dist");
    println!("cargo:rerun-if-changed=build.rs");

    let manifest_dir =
        PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let dist = manifest_dir.join("html").join("dist");
    let index_path = dist.join("index.html");
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));
    let out_path = out_dir.join("embedded_assets.rs");

    let mut assets = Vec::new();
    let has_index = index_path.is_file();
    if has_index {
        collect_files(&dist, &dist, &mut assets);
        assets.sort_by(|left, right| left.0.cmp(&right.0));
        println!("cargo:rerun-if-changed={}", index_path.display());
        for (_, path) in &assets {
            println!("cargo:rerun-if-changed={}", path.display());
        }
    }

    let mut generated = String::new();
    if has_index {
        generated.push_str("pub const EMBEDDED_INDEX_HTML: &[u8] = include_bytes!(");
        generated.push_str(&format!("{:?}", index_path.display().to_string()));
        generated.push_str(");\n\n");
        generated.push_str(
            "pub struct EmbeddedAsset {\n    pub path: &'static str,\n    pub content_type: &'static str,\n    pub bytes: &'static [u8],\n}\n\n",
        );
        generated.push_str("pub static EMBEDDED_ASSETS: &[EmbeddedAsset] = &[\n");
        for (relative, path) in &assets {
            let content_type = content_type_for(relative);
            generated.push_str(&format!(
                "    EmbeddedAsset {{\n        path: {:?},\n        content_type: {:?},\n        bytes: include_bytes!({:?}),\n    }},\n",
                format!("/static/{relative}"),
                content_type,
                path.display().to_string()
            ));
        }
        generated.push_str("];\n");
    } else {
        println!(
            "cargo:warning=html/dist is missing; building without the embedded frontend (run `cd html && bun install && bun run build`)"
        );
        generated.push_str(
            "pub const EMBEDDED_INDEX_HTML: &[u8] = b\"<!doctype html><html lang=\\\"zh-CN\\\"><head><meta charset=\\\"utf-8\\\"><title>OxyProbe</title></head><body><p>Frontend bundle missing. Run <code>cd html &amp;&amp; bun install &amp;&amp; bun run build</code> and rebuild oxyprobe.</p></body></html>\";\n\n",
        );
        generated.push_str(
            "pub struct EmbeddedAsset {\n    pub path: &'static str,\n    pub content_type: &'static str,\n    pub bytes: &'static [u8],\n}\n\npub static EMBEDDED_ASSETS: &[EmbeddedAsset] = &[];\n",
        );
    }

    fs::write(&out_path, generated).expect("write embedded_assets.rs");
}

fn collect_files(root: &Path, dir: &Path, assets: &mut Vec<(String, PathBuf)>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_files(root, &path, assets);
            continue;
        }
        let Ok(relative) = path.strip_prefix(root) else {
            continue;
        };
        let relative = relative.to_string_lossy().replace('\\', "/");
        // index.html is embedded separately and served for `/` and `/admin`.
        if relative == "index.html" {
            continue;
        }
        assets.push((relative, path));
    }
}

fn content_type_for(relative: &str) -> &'static str {
    let extension = Path::new(relative)
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    match extension.as_str() {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "ico" => "image/x-icon",
        "webp" => "image/webp",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "ttf" => "font/ttf",
        "wasm" => "application/wasm",
        _ => "application/octet-stream",
    }
}
