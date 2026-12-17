//! Speech model manager: Parakeet is downloaded on first launch (not shipped in the app) into
//! `<data dir>/models/stt-parakeet/` (macOS: `~/Library/Application Support/Wingman/models/`).
//! An existing copy is reused. Download = `curl` + `tar` (both ship with macOS, Windows 10+
//! and Linux), progress = bytes on disk / known archive size.

use std::path::PathBuf;
use std::process::Command;
use std::sync::Mutex;

use crate::stt::{MODEL_DIR_NAME, RESOURCE_DIR};

pub const PARAKEET_URL: &str = "https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/sherpa-onnx-nemo-parakeet-tdt-0.6b-v3-int8.tar.bz2";
/// Published by GitHub for this file. A download that doesn't match is thrown away.
const PARAKEET_SHA256: &str = "a2bc508667e1016024d4a335627c1f3d866a0b9e70a2279fed299b18e756e3d1";
/// Archive size (content-length, checked 15 Dec 2026). Used for the progress bar only.
pub const PARAKEET_ARCHIVE_BYTES: u64 = 488_251_891;

#[derive(Debug, Clone, PartialEq, Default)]
pub enum ModelState {
    #[default]
    Available,
    Missing,
    /// 0.0..=1.0 while downloading; 1.0 while unpacking.
    Downloading(f32),
    Unpacking,
    Failed(String),
}

#[derive(Default)]
struct Dl {
    running: bool,
    unpacking: bool,
    error: Option<String>,
}

static DL: Mutex<Dl> = Mutex::new(Dl { running: false, unpacking: false, error: None });

/// `<data dir>/models/stt-parakeet` — where the app looks first and downloads to.
pub fn parakeet_root() -> PathBuf {
    wingman_core::config::data_dir().join("models").join(RESOURCE_DIR)
}

fn archive_path() -> PathBuf {
    parakeet_root().join(".download.tar.bz2")
}

pub fn parakeet_state() -> ModelState {
    let dl = DL.lock().unwrap_or_else(|e| e.into_inner());
    if dl.unpacking {
        return ModelState::Unpacking;
    }
    if dl.running {
        let got = std::fs::metadata(archive_path()).map(|m| m.len()).unwrap_or(0);
        return ModelState::Downloading((got as f32 / PARAKEET_ARCHIVE_BYTES as f32).clamp(0.0, 1.0));
    }
    if let Some(e) = &dl.error {
        return ModelState::Failed(e.clone());
    }
    drop(dl);
    if crate::stt::find_model_dir().is_some() { ModelState::Available } else { ModelState::Missing }
}

/// Start downloading Parakeet in the background (no-op if present or already running).
pub fn start_parakeet_download() {
    {
        let mut dl = DL.lock().unwrap_or_else(|e| e.into_inner());
        if dl.running || crate::stt::find_model_dir().is_some() {
            return;
        }
        dl.running = true;
        dl.unpacking = false;
        dl.error = None;
    }
    std::thread::Builder::new()
        .name("wingman-model-download".into())
        .spawn(|| {
            let res = download_and_unpack();
            let mut dl = DL.lock().unwrap_or_else(|e| e.into_inner());
            dl.running = false;
            dl.unpacking = false;
            dl.error = res.err();
        })
        .ok();
}

fn sha256(path: &std::path::Path) -> std::io::Result<String> {
    use sha2::Digest;
    let (mut file, mut hash, mut buf) = (std::fs::File::open(path)?, sha2::Sha256::new(), vec![0u8; 1 << 20]);
    loop {
        match std::io::Read::read(&mut file, &mut buf)? {
            0 => break,
            n => hash.update(&buf[..n]),
        }
    }
    Ok(hash.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

#[cfg(test)]
#[test]
fn downloads_are_checked() {
    let path = std::env::temp_dir().join(format!("wingman-sha-{}", std::process::id()));
    std::fs::write(&path, "abc").unwrap();
    assert_eq!(sha256(&path).unwrap(), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    std::fs::remove_file(path).unwrap();
}

fn download_and_unpack() -> Result<(), String> {
    let root = parakeet_root();
    std::fs::create_dir_all(&root).map_err(|e| format!("could not create {}: {e}", root.display()))?;
    let archive = archive_path();
    // `-C -` resumes a half-finished download.
    let ok = Command::new("curl")
        .args(["-fsSL", "--retry", "3", "-C", "-", "-o"])
        .arg(&archive)
        .arg(PARAKEET_URL)
        .status()
        .map_err(|e| format!("curl: {e}"))?
        .success();
    if !ok {
        return Err("Download failed. Check the internet connection and try again.".into());
    }
    DL.lock().unwrap_or_else(|e| e.into_inner()).unpacking = true;
    if sha256(&archive).map_err(|e| format!("could not check the download: {e}"))? != PARAKEET_SHA256 {
        let _ = std::fs::remove_file(&archive);
        return Err("The speech model download was damaged or changed. Try again.".into());
    }
    let ok = Command::new("tar")
        .arg("xjf")
        .arg(&archive)
        .arg("-C")
        .arg(&root)
        .status()
        .map_err(|e| format!("tar: {e}"))?
        .success();
    let _ = std::fs::remove_file(&archive);
    if !ok || !root.join(MODEL_DIR_NAME).is_dir() {
        return Err("Could not unpack the speech model.".into());
    }
    Ok(())
}
