//! Resolve the bundled Pi runtime (Node, Pi CLI, Wingman extension) per OS.
//!
//! Layout produced by `scripts/fetch-pi.sh`:
//!
//! ```text
//! resources/pi/ (or Contents/Resources/pi, /usr/share/wingman/pi)
//!   node (node.exe on Windows)
//!   dist/cli.js
//!   wingman.ts
//!   manifest.json
//! ```
//!
//! Dev overrides: `WINGMAN_PI_NODE` (node binary), `WINGMAN_PI_DIR` (runtime dir).

use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    MacOs,
    Windows,
    Linux,
}

impl Platform {
    pub const fn current() -> Self {
        if cfg!(target_os = "macos") {
            Platform::MacOs
        } else if cfg!(target_os = "windows") {
            Platform::Windows
        } else {
            Platform::Linux
        }
    }
}

/// Resolved paths to the bundled runtime; `exists` says whether all files are on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PiRuntime {
    pub dir: PathBuf,
    pub node: PathBuf,
    pub cli: PathBuf,
    pub extension: PathBuf,
}

/// Directory that holds the bundled Pi runtime for a platform and app executable.
pub fn pi_dir_for(platform: Platform, exe: &Path) -> PathBuf {
    match platform {
        Platform::MacOs => {
            // Inside a .app: Contents/MacOS/<exe> → Contents/Resources/pi.
            if let Some(macos_dir) = exe.parent() {
                let in_bundle = macos_dir.file_name().is_some_and(|n| n == "MacOS")
                    && macos_dir.parent().and_then(Path::file_name).is_some_and(|n| n == "Contents");
                if in_bundle {
                    return macos_dir.parent().unwrap().join("Resources").join("pi");
                }
            }
            // Dev build: beside the executable.
            exe.parent().unwrap_or(Path::new(".")).join("resources").join("pi")
        }
        Platform::Windows => {
            // Split on both separators so the Windows layout is testable on any host.
            let s = exe.to_string_lossy();
            let dir = match s.rfind(['\\', '/']) {
                Some(i) if i > 0 => PathBuf::from(&s[..i]),
                _ => PathBuf::from("."),
            };
            dir.join("resources").join("pi")
        }
        Platform::Linux => PathBuf::from("/usr/share/wingman/pi"),
    }
}

pub fn node_name(platform: Platform) -> &'static str {
    match platform {
        Platform::Windows => "node.exe",
        _ => "node",
    }
}

/// Pure path resolution (no filesystem checks).
pub fn paths_for(platform: Platform, exe: &Path, env_dir: Option<&Path>, env_node: Option<&Path>) -> PiRuntime {
    let dir = env_dir.map(Path::to_path_buf).unwrap_or_else(|| pi_dir_for(platform, exe));
    let node = env_node.map(Path::to_path_buf).unwrap_or_else(|| dir.join(node_name(platform)));
    PiRuntime { cli: dir.join("dist").join("cli.js"), extension: dir.join("wingman.ts"), node, dir }
}

/// Resolve and verify that the runtime files exist. Returns `None` when the
/// bundle is not installed (the app then reports Pi unavailable).
pub fn resolve_in(platform: Platform, exe: &Path, env_dir: Option<&Path>, env_node: Option<&Path>) -> Option<PiRuntime> {
    let rt = paths_for(platform, exe, env_dir, env_node);
    (rt.node.is_file() && rt.cli.is_file() && rt.extension.is_file()).then_some(rt)
}

/// Resolve using the running executable and process environment.
pub fn resolve() -> Option<PiRuntime> {
    let exe = std::env::current_exe().ok()?;
    let env_dir = std::env::var_os("WINGMAN_PI_DIR").map(PathBuf::from);
    let env_node = std::env::var_os("WINGMAN_PI_NODE").map(PathBuf::from);
    if let Some(rt) = resolve_in(Platform::current(), &exe, env_dir.as_deref(), env_node.as_deref()) {
        return Some(rt);
    }
    if env_dir.is_some() {
        return None;
    }
    // Dev fallback: the repo's resources/pi next to the workspace root.
    let mut candidates = vec![PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../resources/pi")];
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join("resources").join("pi"));
    }
    for root in candidates {
        if let Some(rt) = resolve_in(Platform::current(), &exe, Some(&root), env_node.as_deref()) {
            return Some(rt);
        }
    }
    None
}
