//! Images pasted into terminals of remote sessions. The client's clipboard
//! is not reachable from here, so the client sends the image; it is kept in
//! the agent's private folder for a few days and Claude Code gets its path.

use std::fs;
use std::path::Path;
use std::time::{Duration, SystemTime};

use anyhow::{Context, bail};
use base64::Engine;

use crate::paths::write_private;

/// The largest image accepted (decoded).
const MAX_IMAGE: usize = 10 * 1024 * 1024;
/// Pasted images are removed after this long.
const KEEP: Duration = Duration::from_secs(3 * 24 * 3600);
const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";

fn folder(state: &Path) -> std::path::PathBuf {
    state.join("pastes")
}

/// Stores a PNG under a new name; returns its path.
pub fn save(state: &Path, png_base64: &str) -> anyhow::Result<String> {
    if png_base64.len() > MAX_IMAGE / 3 * 4 + 4 {
        bail!("the image is larger than {} MB", MAX_IMAGE / 1024 / 1024);
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(png_base64)
        .context("the image is not base64")?;
    if !bytes.starts_with(PNG_SIGNATURE) {
        bail!("only PNG images are accepted");
    }
    forget_old(state);
    let path = folder(state).join(format!("{}.png", uuid::Uuid::new_v4().simple()));
    write_private(&path, &bytes)?;
    Ok(path.to_string_lossy().into_owned())
}

/// Removes pasted images older than a few days.
pub fn forget_old(state: &Path) {
    let Ok(entries) = fs::read_dir(folder(state)) else {
        return;
    };
    let now = SystemTime::now();
    for entry in entries.flatten() {
        let old = entry
            .metadata()
            .and_then(|metadata| metadata.modified())
            .is_ok_and(|modified| now.duration_since(modified).unwrap_or_default() > KEEP);
        if old && entry.path().extension().is_some_and(|ext| ext == "png") {
            let _ = fs::remove_file(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saves_only_png() {
        let state = std::env::temp_dir().join(format!("rh-images-{}", std::process::id()));
        let png = [PNG_SIGNATURE, b"rest of the image"].concat();
        let encoded = base64::engine::general_purpose::STANDARD.encode(&png);
        let path = save(&state, &encoded).unwrap();
        assert_eq!(fs::read(&path).unwrap(), png);
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
        }
        assert!(path.starts_with(&state.join("pastes").to_string_lossy().into_owned()));
        let script = base64::engine::general_purpose::STANDARD.encode(b"#!/bin/sh\nrm -rf ~");
        assert!(save(&state, &script).is_err());
        assert!(save(&state, "not base64!").is_err());
        fs::remove_dir_all(&state).unwrap();
    }
}
