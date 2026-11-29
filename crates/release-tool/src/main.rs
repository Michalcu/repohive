//! Publishing an update to the update server (called by `scripts/release.sh`).
//!
//!   release-tool keygen [--force]
//!       Creates the signing key (on this computer only) and writes the public
//!       key to packaging/update-key.pub, from where it is built into the app.
//!
//!   release-tool check
//!       Checks that the signing key exists and matches packaging/update-key.pub.
//!
//!   release-tool publish --version 0.2.0 --dist dist/0.2.0 --www <dir> [--notes TEXT]
//!       Copies the packages to <www>/<version>/, writes and signs latest.json
//!       and regenerates the download page index.html.
//!
//!   release-tool github --version 0.2.0 --dist <dir> [--notes TEXT]
//!       Writes and signs latest.json for the packages of one GitHub release
//!       (downloaded into <dir>); the files are named without folders, as the
//!       app fetches them next to latest.json from the release.

use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use ed25519_dalek::{Signer, SigningKey};
use infrastructure::updates::{Asset, MANIFEST_FILE, Manifest, SIGNATURE_FILE, sha256_hex};

const PUBLIC_KEY_FILE: &str = "packaging/update-key.pub";

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("keygen") => keygen(args.iter().any(|a| a == "--force")),
        Some("check") => check_key().map(|_| println!("The signing key is fine.")),
        Some("publish") => publish(&Options::parse(&args[1..])?),
        Some("github") => github(&Options::parse_github(&args[1..])?),
        _ => {
            eprintln!(
                "usage: release-tool keygen [--force]\n       \
                 release-tool check\n       \
                 release-tool publish --version V --dist DIR --www DIR [--notes TEXT]\n       \
                 release-tool github --version V --dist DIR [--notes TEXT]"
            );
            std::process::exit(2);
        }
    }
}

/// The signing key lives outside the repository; backing it up is up to the user.
fn key_path() -> anyhow::Result<PathBuf> {
    if let Some(path) = std::env::var_os("REPOHIVE_SIGNING_KEY") {
        return Ok(PathBuf::from(path));
    }
    let dirs = directories::ProjectDirs::from("", "", "repohive-release")
        .context("the configuration folder is unknown")?;
    Ok(dirs.config_dir().join("update-signing.key"))
}

fn keygen(force: bool) -> anyhow::Result<()> {
    let path = key_path()?;
    if path.exists() && !force {
        bail!(
            "The key {} exists. A new key means that existing installations stop \
             accepting updates; replace it only with --force.",
            path.display()
        );
    }
    let mut seed = [0u8; 32];
    getrandom::fill(&mut seed).map_err(|e| anyhow::anyhow!("random data: {e}"))?;
    let key = SigningKey::from_bytes(&seed);

    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    write_private(&path, &BASE64.encode(seed))?;
    let public = BASE64.encode(key.verifying_key().to_bytes());
    std::fs::write(PUBLIC_KEY_FILE, format!("{public}\n"))?;

    println!(
        "Private key: {} (back it up, never upload it)",
        path.display()
    );
    println!("Public key:  {PUBLIC_KEY_FILE} (built into the app)");
    Ok(())
}

#[cfg(unix)]
fn write_private(path: &Path, content: &str) -> anyhow::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    writeln!(file, "{content}")?;
    Ok(())
}

#[cfg(not(unix))]
fn write_private(path: &Path, content: &str) -> anyhow::Result<()> {
    std::fs::write(path, format!("{content}\n"))?;
    Ok(())
}

fn load_key() -> anyhow::Result<SigningKey> {
    let path = key_path()?;
    let text = std::fs::read_to_string(&path).with_context(|| {
        format!(
            "The signing key {} is missing; create it: cargo run -p release-tool -- keygen",
            path.display()
        )
    })?;
    let seed: [u8; 32] = BASE64
        .decode(text.trim())
        .ok()
        .and_then(|b| b.try_into().ok())
        .context("the signing key is damaged")?;
    Ok(SigningKey::from_bytes(&seed))
}

struct Options {
    version: String,
    dist: PathBuf,
    www: PathBuf,
    notes: String,
}

impl Options {
    fn parse(args: &[String]) -> anyhow::Result<Self> {
        let value = |name: &str| {
            args.iter()
                .position(|a| a == name)
                .and_then(|i| args.get(i + 1))
                .cloned()
        };
        Ok(Self {
            version: value("--version").context("--version is missing")?,
            dist: value("--dist").context("--dist is missing")?.into(),
            www: value("--www").context("--www is missing")?.into(),
            notes: value("--notes").unwrap_or_default(),
        })
    }
}

impl Options {
    /// Options of `github`: the manifest is written into the dist folder.
    fn parse_github(args: &[String]) -> anyhow::Result<Self> {
        let value = |name: &str| {
            args.iter()
                .position(|a| a == name)
                .and_then(|i| args.get(i + 1))
                .cloned()
        };
        let dist: PathBuf = value("--dist").context("--dist is missing")?.into();
        Ok(Self {
            version: value("--version").context("--version is missing")?,
            www: dist.clone(),
            dist,
            notes: value("--notes").unwrap_or_default(),
        })
    }
}

/// A package next to latest.json, named without a folder.
fn local_asset(source: &Path) -> anyhow::Result<Asset> {
    let bytes = std::fs::read(source)?;
    let name = source
        .file_name()
        .and_then(|n| n.to_str())
        .context("file name")?;
    Ok(Asset {
        file: name.to_owned(),
        sha256: sha256_hex(&bytes),
        size: bytes.len() as u64,
    })
}

/// latest.json and its signature for the packages of a GitHub release.
fn github(options: &Options) -> anyhow::Result<()> {
    let key = check_key()?;
    let deb = find(&options.dist, "_amd64.deb")?;
    let setup = find(&options.dist, "-setup.exe")?;
    let pacman = find(&options.dist, "-x86_64.pkg.tar.zst")?;
    if deb.is_none() && setup.is_none() && pacman.is_none() {
        bail!(
            "{} holds no .deb, pacman package or Windows installer.",
            options.dist.display()
        );
    }
    let manifest = Manifest {
        version: options.version.clone(),
        published: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        notes: options.notes.trim().to_owned(),
        linux: deb.as_deref().map(local_asset).transpose()?,
        windows: setup.as_deref().map(local_asset).transpose()?,
        arch: pacman.as_deref().map(local_asset).transpose()?,
    };
    let bytes = serde_json::to_vec_pretty(&manifest)?;
    let signature = BASE64.encode(key.sign(&bytes).to_bytes());
    std::fs::write(options.dist.join(SIGNATURE_FILE), format!("{signature}\n"))?;
    std::fs::write(options.dist.join(MANIFEST_FILE), &bytes)?;
    println!(
        "Signed {} and {} in {}",
        MANIFEST_FILE,
        SIGNATURE_FILE,
        options.dist.display()
    );
    Ok(())
}

/// A file in `dir` whose name ends with a suffix (e.g. `_amd64.deb`).
fn find(dir: &Path, suffix: &str) -> anyhow::Result<Option<PathBuf>> {
    for entry in std::fs::read_dir(dir).with_context(|| format!("{}", dir.display()))? {
        let path = entry?.path();
        if path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.ends_with(suffix))
        {
            return Ok(Some(path));
        }
    }
    Ok(None)
}

/// Copies a package to `<www>/<version>/` and returns its manifest entry.
fn copy_asset(source: &Path, www: &Path, version: &str) -> anyhow::Result<Asset> {
    let bytes = std::fs::read(source)?;
    let name = source
        .file_name()
        .and_then(|n| n.to_str())
        .context("file name")?;
    std::fs::write(www.join(version).join(name), &bytes)?;
    Ok(Asset {
        file: format!("{version}/{name}"),
        sha256: sha256_hex(&bytes),
        size: bytes.len() as u64,
    })
}

/// The signing key that matches the public key built into the app.
fn check_key() -> anyhow::Result<SigningKey> {
    let key = load_key()?;
    let published_key = std::fs::read_to_string(PUBLIC_KEY_FILE).unwrap_or_default();
    if published_key.trim() != BASE64.encode(key.verifying_key().to_bytes()) {
        bail!("{PUBLIC_KEY_FILE} does not match the signing key; the app would reject the update.");
    }
    Ok(key)
}

fn publish(options: &Options) -> anyhow::Result<()> {
    let key = check_key()?;

    let version_dir = options.www.join(&options.version);
    std::fs::create_dir_all(&version_dir)?;

    let deb = find(&options.dist, "_amd64.deb")?;
    let setup = find(&options.dist, "-setup.exe")?;
    let zip = find(&options.dist, "-windows-x86_64.zip")?;
    let pacman = find(&options.dist, "-x86_64.pkg.tar.zst")?;
    if deb.is_none() && setup.is_none() && pacman.is_none() {
        bail!(
            "{} holds neither a .deb nor a Windows installer.",
            options.dist.display()
        );
    }

    let manifest = Manifest {
        version: options.version.clone(),
        published: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        notes: options.notes.trim().to_owned(),
        linux: deb
            .map(|p| copy_asset(&p, &options.www, &options.version))
            .transpose()?,
        windows: setup
            .map(|p| copy_asset(&p, &options.www, &options.version))
            .transpose()?,
        arch: pacman
            .map(|p| copy_asset(&p, &options.www, &options.version))
            .transpose()?,
    };
    // The portable build is for downloading only, not for automatic installation.
    let portable = zip
        .map(|p| copy_asset(&p, &options.www, &options.version))
        .transpose()?;

    let assets: Vec<&Asset> = [
        &manifest.linux,
        &manifest.arch,
        &manifest.windows,
        &portable,
    ]
    .into_iter()
    .flatten()
    .collect();
    let sums: String = assets
        .iter()
        .map(|a| {
            format!(
                "{}  {}\n",
                a.sha256,
                a.file.rsplit('/').next().unwrap_or(&a.file)
            )
        })
        .collect();
    std::fs::write(version_dir.join("SHA256SUMS"), sums)?;
    std::fs::write(
        version_dir.join("manifest.json"),
        serde_json::to_vec_pretty(&manifest)?,
    )?;

    // Sign exactly the written bytes; latest.json is replaced only after signing.
    let bytes = serde_json::to_vec_pretty(&manifest)?;
    let signature = BASE64.encode(key.sign(&bytes).to_bytes());
    std::fs::write(options.www.join(SIGNATURE_FILE), format!("{signature}\n"))?;
    std::fs::write(options.www.join(MANIFEST_FILE), &bytes)?;

    std::fs::write(
        options.www.join("index.html"),
        index_html(&options.www, &manifest, portable.as_ref())?,
    )?;
    println!(
        "Published version {} to {}",
        options.version,
        options.www.display()
    );
    Ok(())
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn size_text(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / 1_048_576.0)
}

/// The download page: the newest version with links and checksums, older
/// versions (folders on the server) below.
fn index_html(www: &Path, latest: &Manifest, portable: Option<&Asset>) -> anyhow::Result<String> {
    let row = |label: &str, asset: &Asset| {
        let name = asset.file.rsplit('/').next().unwrap_or(&asset.file);
        format!(
            "<tr><td>{label}</td><td><a href=\"{file}\">{name}</a></td><td>{size}</td>\
             <td><code>{sha}</code></td></tr>\n",
            file = escape(&asset.file),
            name = escape(name),
            size = size_text(asset.size),
            sha = asset.sha256,
        )
    };
    let mut rows = String::new();
    if let Some(a) = &latest.windows {
        rows += &row("Windows installer", a);
    }
    if let Some(a) = portable {
        rows += &row("Windows portable (zip)", a);
    }
    if let Some(a) = &latest.linux {
        rows += &row("Linux .deb package (Debian, Ubuntu, Mint)", a);
    }
    if let Some(a) = &latest.arch {
        rows += &row("Linux pacman package (Arch, CachyOS, Manjaro)", a);
    }

    let mut versions: Vec<String> = std::fs::read_dir(www)?
        .filter_map(Result::ok)
        .filter(|e| e.path().is_dir())
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|v| *v != latest.version)
        .collect();
    // Newest first; names that are not versions alphabetically.
    versions.sort_by(|a, b| {
        use infrastructure::updates::is_newer;
        if is_newer(a, b) {
            std::cmp::Ordering::Less
        } else if is_newer(b, a) {
            std::cmp::Ordering::Greater
        } else {
            a.cmp(b)
        }
    });
    let older: String = versions
        .iter()
        .map(|v| format!("<li><a href=\"{0}/\">{0}</a></li>\n", escape(v)))
        .collect();
    let notes = if latest.notes.is_empty() {
        String::new()
    } else {
        format!(
            "<p class=\"notes\">{}</p>",
            escape(&latest.notes).replace('\n', "<br>")
        )
    };

    Ok(format!(
        r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>RepoHive downloads</title>
<style>
  :root {{ color-scheme: dark; }}
  body {{ margin: 0; padding: 32px 16px; background: #1b1c1f; color: #e8e9ec;
         font: 15px/1.5 system-ui, sans-serif; }}
  main {{ max-width: 960px; margin: 0 auto; }}
  h1 {{ margin: 0 0 4px; font-size: 26px; }}
  .meta {{ color: #9a9ca3; margin: 0 0 20px; }}
  .notes {{ background: #232428; border-radius: 6px; padding: 12px 16px; }}
  table {{ width: 100%; border-collapse: collapse; margin: 20px 0; }}
  th, td {{ text-align: left; padding: 8px; border-bottom: 1px solid #34363c; vertical-align: top; }}
  th {{ color: #9a9ca3; font-size: 12px; text-transform: uppercase; }}
  a {{ color: #4c8dff; }}
  code {{ font-size: 11px; color: #9a9ca3; word-break: break-all; }}
  td:nth-child(3) {{ white-space: nowrap; }}
  @media (max-width: 640px) {{ td:nth-child(4), th:nth-child(4) {{ display: none; }} }}
</style>
</head>
<body>
<main>
<h1>RepoHive {version}</h1>
<p class="meta">Released {published}</p>
{notes}
<table>
<tr><th>Package</th><th>File</th><th>Size</th><th>SHA-256</th></tr>
{rows}</table>
<p class="meta">Files can be shared further. Recipients can check them against the
SHA-256 sums (Windows: <code>certutil -hashfile FILE SHA256</code>,
Linux: <code>sha256sum FILE</code>).</p>
{older_section}
<p class="meta">RepoHive is MIT licensed; the packages list the licenses of the libraries
built into it (THIRD-PARTY-LICENSES.html).</p>
<p><a href="https://slint.dev"><img src="https://raw.githubusercontent.com/slint-ui/slint/master/logo/MadeWithSlint-logo-whitebg.png"
  alt="Made with Slint" height="64"></a></p>
</main>
</body>
</html>
"#,
        version = escape(&latest.version),
        published = escape(&latest.published.replace('T', " ").replace('Z', " UTC")),
        older_section = if older.is_empty() {
            String::new()
        } else {
            format!("<h2>Older versions</h2>\n<ul>\n{older}</ul>")
        },
    ))
}
