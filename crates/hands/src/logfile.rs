//! Send stderr to a log file when running as an installed app (GUI apps have no terminal).

use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;

unsafe extern "C" {
    fn dup2(src: i32, dst: i32) -> i32;
}

/// `~/Library/Logs/Wingman/wingman.log` on macOS, `$TMP/wingman.log` elsewhere.
pub fn log_path() -> PathBuf {
    if cfg!(target_os = "macos")
        && let Some(home) = std::env::var_os("HOME")
    {
        return PathBuf::from(home).join("Library/Logs/Wingman/wingman.log");
    }
    std::env::temp_dir().join("wingman.log")
}

/// Redirect this process's stderr to the log file (truncated at each launch, last launch kept as
/// `wingman.prev.log`). Returns the path on success.
pub fn redirect_stderr() -> Option<PathBuf> {
    let path = log_path();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).ok()?;
    }
    if path.exists() {
        let _ = std::fs::rename(&path, path.with_file_name("wingman.prev.log"));
    }
    // It can hold text from the screen, so only this user may read it.
    let f = std::fs::OpenOptions::new().create_new(true).write(true).mode(0o600).open(&path).ok()?;
    let ok = unsafe { dup2(f.as_raw_fd(), 2) } >= 0;
    // `f` closes on drop; fd 2 keeps its own reference to the file.
    ok.then_some(path)
}
