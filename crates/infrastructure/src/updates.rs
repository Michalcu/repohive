//! Updates from the user's own web server (nginx in Docker, see
//! `packaging/update-server`).
//!
//! The server offers `latest.json` (the newest version) and `latest.json.sig`
//! (an Ed25519 signature of exactly those bytes). The app trusts the manifest
//! only after checking the signature with the public key built into it, and
//! a downloaded package must match the SHA-256 from the manifest. Packages
//! install with administrator rights, so without the signature a forged file
//! on the server would mean root on the computer.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use ed25519_dalek::{Signature, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const MANIFEST_FILE: &str = "latest.json";
pub const SIGNATURE_FILE: &str = "latest.json.sig";

/// Upper limit of a package, so that a broken server cannot fill the disk.
const MAX_PACKAGE_BYTES: u64 = 512 * 1024 * 1024;
/// The manifest and the signature are small; more means a server error.
const MAX_MANIFEST_BYTES: u64 = 256 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub version: String,
    /// Release date (RFC 3339).
    pub published: String,
    pub notes: String,
    /// Debian, Ubuntu, Mint (`.deb`, apt).
    pub linux: Option<Asset>,
    pub windows: Option<Asset>,
    /// Arch, CachyOS, Manjaro (`.pkg.tar.zst`, pacman).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arch: Option<Asset>,
}

/// Which package manager installs the app on Linux.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinuxFlavor {
    Debian,
    Arch,
}

/// An Arch-based system has pacman and no apt.
pub fn linux_flavor() -> LinuxFlavor {
    let has = |path: &str| Path::new(path).exists();
    if has("/usr/bin/pacman") && !has("/usr/bin/apt-get") {
        LinuxFlavor::Arch
    } else {
        LinuxFlavor::Debian
    }
}

/// An installable package; `file` is relative to the server root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Asset {
    pub file: String,
    pub sha256: String,
    pub size: u64,
}

impl Manifest {
    /// The package for the platform the app runs on.
    pub fn current_platform_asset(&self) -> Option<&Asset> {
        if cfg!(windows) {
            self.windows.as_ref()
        } else {
            match linux_flavor() {
                LinuxFlavor::Arch => self.arch.as_ref(),
                LinuxFlavor::Debian => self.linux.as_ref(),
            }
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum UpdateError {
    #[error("no update server is set")]
    NotConfigured,
    #[error("this build has no key to verify updates (built without packaging/update-key.pub)")]
    NoPublicKey,
    #[error("the update server is not reachable: {0}")]
    Network(String),
    #[error(
        "the update signature does not match; the file on the server is damaged or was not published by you"
    )]
    BadSignature,
    #[error("invalid version description on the server: {0}")]
    BadManifest(String),
    #[error("the downloaded package does not match its checksum")]
    ChecksumMismatch,
    #[error("the update has no package for this platform")]
    NoAsset,
    #[error("{0}")]
    Io(String),
    #[error("installation failed: {0}")]
    Install(String),
}

impl From<std::io::Error> for UpdateError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err.to_string())
    }
}

// --- Versions and signatures ----------------------------------------------------

/// `"0.2.10"` → `[0, 2, 10]`; a `v` prefix and a suffix after `-`/`+` are ignored.
fn parse_version(value: &str) -> Option<Vec<u64>> {
    let core = value
        .trim()
        .trim_start_matches('v')
        .split(['-', '+'])
        .next()?;
    core.split('.').map(|part| part.parse().ok()).collect()
}

/// Whether `candidate` is newer than `current` (numerically by parts, missing = 0).
pub fn is_newer(candidate: &str, current: &str) -> bool {
    let (Some(mut a), Some(mut b)) = (parse_version(candidate), parse_version(current)) else {
        return false;
    };
    let len = a.len().max(b.len());
    a.resize(len, 0);
    b.resize(len, 0);
    a > b
}

pub fn parse_public_key(encoded: &str) -> Option<VerifyingKey> {
    let bytes: [u8; 32] = BASE64.decode(encoded.trim()).ok()?.try_into().ok()?;
    VerifyingKey::from_bytes(&bytes).ok()
}

/// Checks the signature of exactly the received bytes, then parses them.
pub fn verify_manifest(
    bytes: &[u8],
    signature_b64: &str,
    key: &VerifyingKey,
) -> Result<Manifest, UpdateError> {
    let signature: [u8; 64] = BASE64
        .decode(signature_b64.trim())
        .ok()
        .and_then(|s| s.try_into().ok())
        .ok_or(UpdateError::BadSignature)?;
    key.verify_strict(bytes, &Signature::from_bytes(&signature))
        .map_err(|_| UpdateError::BadSignature)?;
    let manifest: Manifest =
        serde_json::from_slice(bytes).map_err(|e| UpdateError::BadManifest(e.to_string()))?;
    if parse_version(&manifest.version).is_none() {
        return Err(UpdateError::BadManifest(format!(
            "version \"{}\"",
            manifest.version
        )));
    }
    for asset in [&manifest.linux, &manifest.windows, &manifest.arch]
        .into_iter()
        .flatten()
    {
        // The file name becomes a path on disk: no ".." and no absolute paths.
        if asset
            .file
            .split('/')
            .any(|part| part.is_empty() || part == "..")
            || asset.file.contains('\\')
        {
            return Err(UpdateError::BadManifest(format!("file \"{}\"", asset.file)));
        }
    }
    Ok(manifest)
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

// --- Client ---------------------------------------------------------------------

/// A blocking client; used from its own thread, never from the UI thread.
pub struct UpdateClient {
    base_url: String,
    key: VerifyingKey,
    agent: ureq::Agent,
}

impl UpdateClient {
    pub fn new(base_url: &str, public_key: &str) -> Result<Self, UpdateError> {
        let base_url = base_url.trim().trim_end_matches('/');
        if base_url.is_empty() {
            return Err(UpdateError::NotConfigured);
        }
        let key = parse_public_key(public_key).ok_or(UpdateError::NoPublicKey)?;
        let agent = ureq::Agent::config_builder()
            .timeout_connect(Some(Duration::from_secs(10)))
            .timeout_recv_body(Some(Duration::from_secs(60)))
            .build()
            .into();
        Ok(Self {
            base_url: base_url.to_owned(),
            key,
            agent,
        })
    }

    fn url(&self, path: &str) -> String {
        format!("{}/{path}", self.base_url)
    }

    fn get(&self, path: &str) -> Result<ureq::http::Response<ureq::Body>, UpdateError> {
        self.agent
            .get(&self.url(path))
            .call()
            .map_err(|e| UpdateError::Network(e.to_string()))
    }

    /// Downloads and verifies the description of the newest version.
    pub fn check(&self) -> Result<Manifest, UpdateError> {
        let mut bytes = Vec::new();
        self.get(MANIFEST_FILE)?
            .into_body()
            .into_reader()
            .take(MAX_MANIFEST_BYTES)
            .read_to_end(&mut bytes)
            .map_err(|e| UpdateError::Network(e.to_string()))?;
        let mut signature = String::new();
        self.get(SIGNATURE_FILE)?
            .into_body()
            .into_reader()
            .take(MAX_MANIFEST_BYTES)
            .read_to_string(&mut signature)
            .map_err(|e| UpdateError::Network(e.to_string()))?;
        verify_manifest(&bytes, &signature, &self.key)
    }

    /// Downloads a package into `dir` and checks its SHA-256; `progress(done, total)`.
    pub fn download(
        &self,
        asset: &Asset,
        dir: &Path,
        mut progress: impl FnMut(u64, u64),
    ) -> Result<PathBuf, UpdateError> {
        if asset.size > MAX_PACKAGE_BYTES {
            return Err(UpdateError::BadManifest("package too large".into()));
        }
        std::fs::create_dir_all(dir)?;
        let name = asset.file.rsplit('/').next().unwrap_or(&asset.file);
        let target = dir.join(name);
        let partial = dir.join(format!("{name}.part"));

        let mut reader = self
            .get(&asset.file)?
            .into_body()
            .into_reader()
            .take(MAX_PACKAGE_BYTES);
        let mut file = std::fs::File::create(&partial)?;
        let mut hasher = Sha256::new();
        let mut buffer = vec![0; 64 * 1024];
        let mut done = 0;
        loop {
            let n = reader
                .read(&mut buffer)
                .map_err(|e| UpdateError::Network(e.to_string()))?;
            if n == 0 {
                break;
            }
            hasher.update(&buffer[..n]);
            file.write_all(&buffer[..n])?;
            done += n as u64;
            progress(done, asset.size);
        }
        file.sync_all()?;
        drop(file);

        if !hex(&hasher.finalize()).eq_ignore_ascii_case(asset.sha256.trim()) {
            let _ = std::fs::remove_file(&partial);
            return Err(UpdateError::ChecksumMismatch);
        }
        std::fs::rename(&partial, &target)?;
        Ok(target)
    }

    /// The download page (for downloading by hand or sharing the link).
    pub fn page_url(&self) -> String {
        format!("{}/", self.base_url)
    }
}

// --- Installation ---------------------------------------------------------------

/// Where the .deb package installs the app.
pub const LINUX_INSTALLED_EXE: &str = "/usr/bin/repohive";
/// The switch that starts the app as a separate installer window.
pub const INSTALL_UPDATE_ARG: &str = "--install-update";

/// Starts installing a downloaded package; the running app should quit next.
///
/// Linux: the same binary in installer mode (its own window) installs the
/// package and starts the new version. Windows: the NSIS installer (UAC),
/// which offers to start the app at the end; the running `.exe` must end so
/// that it can be replaced.
pub fn start_install(package: &Path) -> Result<(), UpdateError> {
    let package = std::path::absolute(package)?;
    if cfg!(windows) {
        return launch_windows_installer(&package);
    }
    std::process::Command::new(self_exe())
        .arg(INSTALL_UPDATE_ARG)
        .arg(&package)
        .spawn()
        .map(|_| ())
        .map_err(|e| UpdateError::Install(format!("the installer could not start: {e}")))
}

/// The tool that installs a package, by its file name.
fn install_command(package: &Path) -> (&'static str, Vec<&'static str>) {
    let name = package
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    if name.contains(".pkg.tar") {
        ("/usr/bin/pacman", vec!["-U", "--noconfirm"])
    } else {
        ("/usr/bin/apt-get", vec!["install", "-y", "--reinstall"])
    }
}

/// Linux: `pkexec pacman -U` or `pkexec apt-get install` (the system password
/// dialog); waits for the end.
pub fn install_package(package: &Path) -> Result<(), UpdateError> {
    let (tool, args) = install_command(package);
    if !Path::new(tool).exists() {
        return Err(UpdateError::Install(format!(
            "{tool} is not on this system; the package is for another distribution"
        )));
    }
    if !Path::new("/usr/bin/pkexec").exists() {
        return Err(UpdateError::Install(
            "pkexec is missing (package polkit); install the package by hand".into(),
        ));
    }
    let output = std::process::Command::new("pkexec")
        .arg(tool)
        .args(args)
        .arg(package)
        .output()
        .map_err(|e| UpdateError::Install(format!("pkexec could not start: {e}")))?;
    match output.status.code() {
        Some(0) => Ok(()),
        // pkexec: 126 = dialog dismissed, 127 = not authorized or no polkit agent.
        Some(126) => Err(UpdateError::Install(
            "administrator authentication was cancelled".into(),
        )),
        Some(127) => Err(UpdateError::Install(
            "administrator authentication failed (is a polkit agent running?)".into(),
        )),
        _ => Err(UpdateError::Install(
            String::from_utf8_lossy(&output.stderr)
                .lines()
                .rev()
                .find(|l| !l.trim().is_empty())
                .unwrap_or("the package manager failed")
                .to_owned(),
        )),
    }
}

#[cfg(windows)]
fn launch_windows_installer(package: &Path) -> Result<(), UpdateError> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    // `start` goes through ShellExecute, so the installer gets its UAC prompt
    // (a direct CreateProcess fails for an installer that needs elevation).
    std::process::Command::new("cmd")
        .args(["/C", "start", ""])
        .arg(package)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map(|_| ())
        .map_err(|e| UpdateError::Install(e.to_string()))
}

#[cfg(not(windows))]
fn launch_windows_installer(_package: &Path) -> Result<(), UpdateError> {
    Err(UpdateError::Install(
        "Windows installer on another platform".into(),
    ))
}

/// The own binary even after the package manager replaced it (`current_exe`
/// then returns "… (deleted)" on Linux, which does not exist).
fn self_exe() -> PathBuf {
    if cfg!(target_os = "linux") {
        return PathBuf::from("/proc/self/exe");
    }
    std::env::current_exe().unwrap_or_else(|_| PathBuf::from("repohive"))
}

/// The path of the own binary without the Linux suffix " (deleted)".
fn current_exe_path() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let text = exe.to_string_lossy();
    Some(match text.strip_suffix(" (deleted)") {
        Some(original) => PathBuf::from(original),
        None => exe,
    })
}

/// Starts the installed app (the new version after installing, the old one
/// after a failure). Outside a package (development builds) starts itself.
pub fn launch_installed() -> Result<(), UpdateError> {
    let installed = Path::new(LINUX_INSTALLED_EXE);
    let exe = if cfg!(target_os = "linux") && installed.exists() {
        installed.to_path_buf()
    } else {
        self_exe()
    };
    std::process::Command::new(exe).spawn()?;
    Ok(())
}

/// Whether the app runs from an installed package (not from `cargo run`).
pub fn running_from_package() -> bool {
    let Some(exe) = current_exe_path() else {
        return false;
    };
    if cfg!(windows) {
        exe.parent()
            .and_then(Path::file_name)
            .is_some_and(|dir| dir == "RepoHive")
    } else {
        exe == Path::new(LINUX_INSTALLED_EXE)
    }
}

/// Opens an address in the default browser.
pub fn open_in_browser(url: &str) -> Result<(), UpdateError> {
    let mut command = if cfg!(windows) {
        let mut c = std::process::Command::new("explorer");
        c.arg(url);
        c
    } else {
        let mut c = std::process::Command::new("xdg-open");
        c.arg(url);
        c
    };
    command.spawn().map(|_| ()).map_err(UpdateError::from)
}

#[cfg(test)]
mod tests {
    use ed25519_dalek::{Signer, SigningKey};

    use super::*;

    fn key() -> SigningKey {
        SigningKey::from_bytes(&[7; 32])
    }

    fn manifest_json(file: &str) -> Vec<u8> {
        serde_json::to_vec_pretty(&Manifest {
            version: "0.2.0".into(),
            published: "2026-10-30T12:00:00Z".into(),
            notes: "News".into(),
            linux: Some(Asset {
                file: file.into(),
                sha256: "ab".into(),
                size: 10,
            }),
            windows: None,
            arch: None,
        })
        .unwrap()
    }

    #[test]
    fn compares_versions() {
        assert!(is_newer("0.2.0", "0.1.9"));
        assert!(is_newer("0.10.0", "0.9.0"));
        assert!(is_newer("v1.0", "0.99.99"));
        assert!(is_newer("0.1.1", "0.1"));
        assert!(!is_newer("0.1.0", "0.1.0"));
        assert!(!is_newer("0.1", "0.1.0"));
        assert!(!is_newer("0.1.0", "0.2.0"));
        assert!(!is_newer("garbage", "0.1.0"));
        assert!(is_newer("0.2.0-beta", "0.1.0"));
    }

    #[test]
    fn manifest_needs_valid_signature() {
        let signing = key();
        let public = BASE64.encode(signing.verifying_key().to_bytes());
        let verifying = parse_public_key(&public).unwrap();
        let bytes = manifest_json("0.2.0/repohive_0.2.0-1_amd64.deb");
        let signature = BASE64.encode(signing.sign(&bytes).to_bytes());

        let manifest = verify_manifest(&bytes, &signature, &verifying).unwrap();
        assert_eq!(manifest.version, "0.2.0");

        // Changed content, another key and a garbage signature all fail.
        let mut tampered = bytes.clone();
        tampered[10] ^= 1;
        assert!(matches!(
            verify_manifest(&tampered, &signature, &verifying),
            Err(UpdateError::BadSignature)
        ));
        let other = SigningKey::from_bytes(&[8; 32]).verifying_key();
        assert!(verify_manifest(&bytes, &signature, &other).is_err());
        assert!(verify_manifest(&bytes, "xyz", &verifying).is_err());
        assert!(parse_public_key("short").is_none());
    }

    #[test]
    fn rejects_paths_escaping_the_download_dir() {
        let signing = key();
        let verifying = signing.verifying_key();
        for file in ["../etc/passwd", "/abs.deb", "a\\b.exe", "0.2.0//x.deb"] {
            let bytes = manifest_json(file);
            let signature = BASE64.encode(signing.sign(&bytes).to_bytes());
            assert!(
                matches!(
                    verify_manifest(&bytes, &signature, &verifying),
                    Err(UpdateError::BadManifest(_))
                ),
                "{file}"
            );
        }
    }

    #[test]
    fn install_command_follows_the_package_type() {
        assert_eq!(
            install_command(Path::new("/tmp/repohive-0.2.0-1-x86_64.pkg.tar.zst")).0,
            "/usr/bin/pacman"
        );
        assert_eq!(
            install_command(Path::new("/tmp/repohive_0.2.0-1_amd64.deb")).0,
            "/usr/bin/apt-get"
        );
    }

    #[test]
    fn manifest_without_arch_still_parses_and_omits_it() {
        let manifest: Manifest = serde_json::from_slice(&manifest_json("0.2.0/a.deb")).unwrap();
        assert!(manifest.arch.is_none());
        assert!(!serde_json::to_string(&manifest).unwrap().contains("arch"));
    }

    /// A server laid out like GitHub releases: files under `latest/download/`
    /// answer with a redirect to where they are stored.
    fn github_like_server(manifest: Vec<u8>, signature: String, package: Vec<u8>) -> String {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let port = server.server_addr().to_ip().unwrap().port();
        std::thread::spawn(move || {
            for request in server.incoming_requests() {
                let url = request.url().to_owned();
                let response = match url.as_str() {
                    "/latest/download/latest.json" => {
                        tiny_http::Response::from_data(manifest.clone())
                    }
                    "/latest/download/latest.json.sig" => {
                        tiny_http::Response::from_data(signature.clone().into_bytes())
                    }
                    "/latest/download/repohive_9.9.9-1_amd64.deb" => {
                        tiny_http::Response::from_data(Vec::new())
                            .with_status_code(302)
                            .with_header(
                                format!("Location: http://127.0.0.1:{port}/storage/pkg")
                                    .parse::<tiny_http::Header>()
                                    .unwrap(),
                            )
                    }
                    "/storage/pkg" => tiny_http::Response::from_data(package.clone()),
                    _ => tiny_http::Response::from_data(Vec::new()).with_status_code(404),
                };
                let _ = request.respond(response);
            }
        });
        format!("http://127.0.0.1:{port}/latest/download/")
    }

    #[test]
    fn checks_and_downloads_through_redirects() {
        let signing = key();
        let public = BASE64.encode(signing.verifying_key().to_bytes());
        let package = b"package bytes".to_vec();
        let manifest = serde_json::to_vec_pretty(&Manifest {
            version: "9.9.9".into(),
            published: "2026-11-29T12:00:00Z".into(),
            notes: String::new(),
            linux: Some(Asset {
                file: "repohive_9.9.9-1_amd64.deb".into(),
                sha256: sha256_hex(&package),
                size: package.len() as u64,
            }),
            windows: None,
            arch: None,
        })
        .unwrap();
        let signature = BASE64.encode(signing.sign(&manifest).to_bytes());
        let base = github_like_server(manifest, signature, package.clone());

        let client = UpdateClient::new(&base, &public).unwrap();
        let checked = client.check().unwrap();
        assert_eq!(checked.version, "9.9.9");
        let dir = std::env::temp_dir().join(format!("repohive-update-{}", uuid::Uuid::new_v4()));
        let path = client
            .download(checked.linux.as_ref().unwrap(), &dir, |_, _| {})
            .unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), package);

        let mut wrong = checked.linux.clone().unwrap();
        wrong.sha256 = sha256_hex(b"other");
        assert!(matches!(
            client.download(&wrong, &dir, |_, _| {}),
            Err(UpdateError::ChecksumMismatch)
        ));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn hashes_hex() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn client_requires_url_and_key() {
        let public = BASE64.encode(key().verifying_key().to_bytes());
        assert!(matches!(
            UpdateClient::new("  ", &public),
            Err(UpdateError::NotConfigured)
        ));
        assert!(matches!(
            UpdateClient::new("http://x", ""),
            Err(UpdateError::NoPublicKey)
        ));
        let client = UpdateClient::new("http://updates.example.invalid:8099/", &public).unwrap();
        assert_eq!(
            client.url(MANIFEST_FILE),
            "http://updates.example.invalid:8099/latest.json"
        );
        assert_eq!(client.page_url(), "http://updates.example.invalid:8099/");
    }
}
