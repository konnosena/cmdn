use std::{
    env, fs,
    path::{Path, PathBuf},
};

fn main() {
    embed_remote_app();
    // The same sources give the same cmdn.exe, so `npm run package` gives the
    // same build id: the MSVC linker otherwise stamps the link time.
    if env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg-bins=/Brepro");
    }
    tauri_build::build();
}

/// The number in src/remote/protocol.json, which says when to change it.
fn remote_protocol(manifest: &Path) -> u32 {
    let path = manifest.join("../src/remote/protocol.json");
    println!("cargo:rerun-if-changed={}", path.display());
    let text = fs::read_to_string(&path).unwrap();
    let value = text
        .split_once("\"protocol\"")
        .and_then(|(_, rest)| rest.trim_start().strip_prefix(':'))
        .map(|rest| {
            rest.trim_start()
                .chars()
                .take_while(char::is_ascii_digit)
                .collect::<String>()
        });
    value
        .and_then(|digits| digits.parse().ok())
        .expect("src/remote/protocol.json needs \"protocol\": <number>")
}

/// Lists the phone web app's files for `include_bytes!`. The folder is built by
/// scripts/build.mjs; without it, cmdn still builds and serves a placeholder.
fn embed_remote_app() {
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let dist = manifest.join("../dist");
    let root = dist.join("remote");
    // A missing path would rerun this script on every build, so watch the
    // nearest folder that exists.
    if let Some(watched) = [&root, &dist].into_iter().find(|path| path.is_dir()) {
        println!("cargo:rerun-if-changed={}", watched.display());
    }
    let mut files = Vec::new();
    collect(&root, &root, &mut files);
    files.sort();
    let mut source = format!(
        "/// See src/remote/protocol.json.\npub const PROTOCOL: u32 = {};\n\n",
        remote_protocol(&manifest)
    );
    source.push_str("pub static FILES: &[(&str, &[u8])] = &[\n");
    for (name, path) in files {
        source.push_str(&format!(
            "    ({name:?}, include_bytes!({:?})),\n",
            path.display().to_string()
        ));
    }
    source.push_str("];\n");
    let update = dist.join("android.update");
    println!("cargo:rerun-if-changed={}", update.display());
    if update.is_file() {
        source.push_str(&format!(
            "pub static ANDROID_UPDATE: &[u8] = include_bytes!({update:?});\n"
        ));
    } else {
        source.push_str("pub static ANDROID_UPDATE: &[u8] = &[];\n");
    }
    let output = PathBuf::from(env::var("OUT_DIR").unwrap()).join("remote_assets.rs");
    fs::write(output, source).unwrap();
}

fn collect(root: &Path, directory: &Path, files: &mut Vec<(String, PathBuf)>) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect(root, &path, files);
        } else if let Ok(relative) = path.strip_prefix(root) {
            let name = relative.to_string_lossy().replace('\\', "/");
            files.push((name, path));
        }
    }
}
