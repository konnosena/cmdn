//! Which phone web app the server hands out: the one built into this exe, or a
//! newer one that `npm run register` installed beside it. A running cmdn then
//! serves a phone-only fix without a restart, which would end every shell.

use std::{
    collections::HashMap,
    env, fs,
    io::Read,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, Instant, SystemTime},
};

use axum::body::Bytes;
use serde::Deserialize;
use sha2::{Digest, Sha256};

use super::assets;
use crate::folders;

/// How long a look at the install folder holds, so requests do not scan it.
pub const RECHECK: Duration = Duration::from_secs(5);
const MANIFEST: &str = "web.json";
const MAX_MANIFEST: u64 = 64 << 10;
const MAX_FILES: usize = 256;
const MAX_FILE: u64 = 8 << 20;
const MAX_TOTAL: u64 = 16 << 20;

/// dist/remote/web.json, written by scripts/build.mjs.
#[derive(Deserialize)]
struct Manifest {
    protocol: u32,
    version: String,
    /// File name to SHA-256, in hex.
    files: HashMap<String, String>,
}

/// One complete set of the web app's files, in memory.
pub struct WebApp {
    pub version: String,
    files: HashMap<String, Bytes>,
}

impl WebApp {
    /// Only names the set lists; a request never becomes a path.
    pub fn get(&self, name: &str) -> Option<Bytes> {
        self.files.get(name).cloned()
    }

    fn embedded() -> Self {
        let version = assets::get(MANIFEST)
            .and_then(|bytes| serde_json::from_slice::<Manifest>(bytes).ok())
            .map(|manifest| manifest.version)
            .unwrap_or_default();
        let files = assets::FILES
            .iter()
            .filter(|(name, _)| *name != MANIFEST)
            .map(|(name, bytes)| (name.to_string(), Bytes::from_static(bytes)))
            .collect();
        Self { version, files }
    }
}

/// A relative name made of plain parts, such as `fonts/symbols.woff2`, that
/// Windows opens as written: no `.` or `..`, no trailing dot, no device name.
fn plain_name(name: &str) -> bool {
    name.len() <= 128
        && name.split('/').all(|part| {
            let stem = part
                .split('.')
                .next()
                .unwrap_or_default()
                .to_ascii_uppercase();
            let numbered = stem.len() == 4
                && (stem.starts_with("COM") || stem.starts_with("LPT"))
                && stem.as_bytes()[3].is_ascii_digit();
            part.bytes()
                .next()
                .is_some_and(|byte| byte.is_ascii_alphanumeric())
                && !part.ends_with('.')
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
                && !matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
                && !numbered
        })
}

/// A regular file of at most `limit` bytes. A link is not followed.
fn read_capped(path: &Path, limit: u64) -> Option<Vec<u8>> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= limit).then_some(bytes)
}

/// The web app in an install folder, if it is for this exe's protocol and
/// every listed file is there with its hash. Copying may still be under way.
fn load(folder: &Path) -> Option<WebApp> {
    let remote = folder.join("remote");
    let manifest: Manifest =
        serde_json::from_slice(&read_capped(&remote.join(MANIFEST), MAX_MANIFEST)?).ok()?;
    let version_ok = (1..=64).contains(&manifest.version.len())
        && manifest
            .version
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric());
    if manifest.protocol != assets::PROTOCOL
        || !version_ok
        || manifest.files.len() > MAX_FILES
        || !manifest.files.contains_key("index.html")
    {
        return None;
    }
    let mut files = HashMap::new();
    let mut total = 0;
    for (name, hash) in manifest.files {
        if !plain_name(&name) || name == MANIFEST {
            return None;
        }
        let bytes = read_capped(&remote.join(&name), MAX_FILE)?;
        total += bytes.len() as u64;
        if total > MAX_TOTAL || !format!("{:x}", Sha256::digest(&bytes)).eq_ignore_ascii_case(&hash)
        {
            return None;
        }
        files.insert(name, Bytes::from(bytes));
    }
    Some(WebApp {
        version: manifest.version,
        files,
    })
}

/// The web app of the most recently installed folder in `root` that was
/// installed after `since`, other than `own`, and that loads in full.
/// `npm run register` makes a new folder for each install, so a folder's
/// creation time is when it was installed, the same order its launcher follows.
pub fn newest(root: &Path, own: &Path, since: SystemTime) -> Option<(SystemTime, WebApp)> {
    let own = own.file_name()?.to_string_lossy();
    let mut installs: Vec<_> = fs::read_dir(root)
        .ok()?
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter(|entry| {
            !entry
                .file_name()
                .to_string_lossy()
                .eq_ignore_ascii_case(&own)
        })
        .filter_map(|entry| {
            let created = entry.metadata().ok()?.created().ok()?;
            (created > since).then(|| (created, entry.path()))
        })
        .collect();
    installs.sort_unstable_by(|a, b| b.cmp(a));
    installs
        .into_iter()
        .find_map(|(created, folder)| Some((created, load(&folder)?)))
}

/// Where the running exe is installed.
struct Install {
    root: PathBuf,
    own: PathBuf,
}

struct Served {
    app: Arc<WebApp>,
    /// When the served files were installed. The built-in ones count as
    /// installed with this exe.
    installed: SystemTime,
    checked: Option<Instant>,
}

pub struct Web {
    install: Option<Install>,
    recheck: Duration,
    served: Mutex<Served>,
}

impl Web {
    /// Looks beside `executable` only when it is installed in `root`.
    pub fn new(executable: &Path, root: &Path, recheck: Duration) -> Self {
        let own = executable
            .parent()
            .filter(|_| folders::is_installed_in(executable, root));
        let installed = own.and_then(|own| fs::metadata(own).ok()?.created().ok());
        let install = own.zip(installed).map(|(own, _)| Install {
            root: root.to_path_buf(),
            own: own.to_path_buf(),
        });
        Self {
            install,
            recheck,
            served: Mutex::new(Served {
                app: Arc::new(WebApp::embedded()),
                installed: installed.unwrap_or(SystemTime::UNIX_EPOCH),
                checked: None,
            }),
        }
    }

    pub fn for_this_exe() -> Self {
        let executable = env::current_exe().unwrap_or_default();
        let root = folders::install_root().unwrap_or_default();
        Self::new(&executable, &root, RECHECK)
    }

    fn served(&self) -> MutexGuard<'_, Served> {
        self.served.lock().unwrap()
    }

    /// The set to serve now. Moves only to a set installed later than the one
    /// served, so a half-copied, changed or deleted folder never replaces it.
    pub async fn current(self: &Arc<Self>) -> Arc<WebApp> {
        let since = {
            let mut served = self.served();
            if self.install.is_none()
                || served
                    .checked
                    .is_some_and(|checked| checked.elapsed() < self.recheck)
            {
                return served.app.clone();
            }
            served.checked = Some(Instant::now());
            served.installed
        };
        let web = self.clone();
        tokio::task::spawn_blocking(move || web.look(since))
            .await
            .unwrap_or_else(|_| self.served().app.clone())
    }

    fn look(&self, since: SystemTime) -> Arc<WebApp> {
        let found = self
            .install
            .as_ref()
            .and_then(|install| newest(&install.root, &install.own, since));
        let mut served = self.served();
        if let Some((installed, app)) = found
            && installed > served.installed
        {
            served.installed = installed;
            served.app = Arc::new(app);
        }
        served.app.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_stay_inside_the_folder() {
        for name in [
            "index.html",
            "fonts/symbols.woff2",
            "app.js.LEGAL.txt",
            "console.js",
            "com10.js",
        ] {
            assert!(plain_name(name), "{name}");
        }
        for name in [
            "",
            "/index.html",
            "fonts/",
            "../index.html",
            "fonts/../../cmdn.exe",
            "./index.html",
            "fonts\\symbols.woff2",
            "C:index.html",
            "index.html:stream",
            "名前.js",
            "a b.js",
            ".hidden",
            "app.js.",
            "con",
            "NUL.js",
            "fonts/aux.woff2",
            "com1.txt",
            "Lpt9.css",
        ] {
            assert!(!plain_name(name), "{name}");
        }
    }

    #[test]
    fn the_built_in_set_has_the_build_version() {
        let app = WebApp::embedded();
        assert!(app.get(MANIFEST).is_none());
        if let Some(manifest) = assets::get(MANIFEST) {
            let manifest: Manifest = serde_json::from_slice(manifest).unwrap();
            assert_eq!(manifest.protocol, assets::PROTOCOL);
            assert_eq!(app.version, manifest.version);
            for (name, hash) in &manifest.files {
                let bytes = app.get(name).unwrap();
                assert_eq!(&format!("{:x}", Sha256::digest(&bytes)), hash, "{name}");
            }
        }
    }
}
