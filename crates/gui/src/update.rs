//! Updates: a newer release on GitHub, downloaded and installed over this program.
//!
//! When the program starts (unless the settings say not to) and from Help > Check for Updates,
//! a thread asks GitHub for the releases of the repository. When one is newer than this program,
//! the user may install it: the download for this installation (see [`Install`]) is checked
//! against its SHA-256 and prepared; then the program closes and the new version starts in its
//! place, with the project that was open:
//!
//! - installed by the Windows installer: the installer of the new version runs, with its
//!   progress window only. It updates the same folder for the same users (asking for the rights
//!   of an administrator when it was installed for all of them), then starts the program;
//! - from the Windows zip or the Linux or macOS tarball: the files of the new version replace
//!   those of the folder. A running program cannot be overwritten on Windows, but it can be
//!   renamed: the old files are renamed `*.update-old` first, and deleted at the next start when
//!   they are still in use (the MCP server, say);
//! - the macOS application: the application of the new disk image replaces the bundle.
//!
//! Only the programs built by the release workflow, which sets `SCANTAILOR_SELF_UPDATE`, install
//! updates themselves: a build from the sources only points to the page of the new release.

use std::ffi::OsString;
use std::fmt;
use std::fs::{self, File};
use std::io::{self, BufReader, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context as _, anyhow, bail, ensure};
use eframe::egui;
use semver::Version;
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::i18n::tr;

/// The releases of the repository, newest first.
const RELEASES_URL: &str =
    "https://api.github.com/repos/lrrosa/ScanTailorRust/releases?per_page=20";
/// The longest wait for the answer to a check.
const CHECK_TIMEOUT: Duration = Duration::from_secs(30);
/// The names of the files an update puts next to those it replaces.
const NEW: &str = "update-new";
const OLD: &str = "update-old";
/// The arguments of the Windows installer of the new version. `/RELAUNCH=1` makes it start the
/// program once it has updated it (see packaging/windows/scantailor-rust.iss).
const INSTALLER_ARGS: &[&str] = &[
    "/SILENT",
    "/SP-",
    "/SUPPRESSMSGBOXES",
    "/NORESTART",
    "/RELAUNCH=1",
];

/// The version of this program.
pub fn current_version() -> Version {
    Version::parse(env!("CARGO_PKG_VERSION")).expect("the version of the package is semver")
}

/// The name of the program in the folder of a release.
fn program_name() -> String {
    format!("scantailor-gui{}", std::env::consts::EXE_SUFFIX)
}

// ---- the installation --------------------------------------------------------------------------

/// How this program was installed, which says how it updates itself.
#[derive(Clone, Debug, PartialEq)]
pub enum Install {
    /// By the Windows installer, in this folder.
    Setup(PathBuf),
    /// The files of the zip or of the tarball, in this folder.
    Folder(PathBuf),
    /// The macOS application: its bundle.
    App(PathBuf),
    /// Not by the program itself.
    Manual(Manual),
}

/// Why the user updates the program by hand.
#[derive(Clone, Debug, PartialEq)]
pub enum Manual {
    /// Built from the sources, not by the release workflow.
    Sources,
    /// The release has no download for this installation.
    NoDownload,
    /// The program cannot write to this folder.
    ReadOnly(PathBuf),
    /// Where the program is cannot be found.
    Unknown(String),
}

impl fmt::Display for Manual {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Sources => {
                f.write_str(tr!("This copy of ScanTailor was built from its sources."))
            }
            Self::NoDownload => f.write_str(tr!("The release has no download for this system.")),
            Self::ReadOnly(dir) => {
                let text = tr!(
                    "ScanTailor cannot write to {folder}.",
                    folder = dir.display()
                );
                f.write_str(&text)
            }
            Self::Unknown(e) => f.write_str(&tr!(
                "ScanTailor cannot tell where it is installed: {error}",
                error = e
            )),
        }
    }
}

impl Install {
    /// The installation of this program.
    pub fn detect() -> Self {
        if option_env!("SCANTAILOR_SELF_UPDATE").is_none() {
            return Self::Manual(Manual::Sources);
        }
        let exe = std::env::current_exe();
        // Without links: the folder the program is really in.
        #[cfg(unix)]
        let exe = exe.and_then(fs::canonicalize);
        let exe = match exe {
            Ok(p) => p,
            Err(e) => return Self::Manual(Manual::Unknown(e.to_string())),
        };
        Self::of(&exe)
    }

    /// The installation of the program `exe`.
    fn of(exe: &Path) -> Self {
        let Some(dir) = exe.parent() else {
            return Self::Manual(Manual::Unknown(exe.display().to_string()));
        };
        if cfg!(windows) && dir.join("unins000.exe").is_file() {
            Self::Setup(dir.to_path_buf())
        } else if cfg!(target_os = "macos")
            && let Some(app) = app_bundle(exe)
        {
            Self::App(app)
        } else {
            Self::Folder(dir.to_path_buf())
        }
    }

    /// The end of the name of the download that updates this installation.
    fn download_suffix(&self) -> Option<&'static str> {
        let x86_64 = cfg!(target_arch = "x86_64");
        match self {
            Self::Setup(_) if x86_64 => Some("-windows-x64-setup.exe"),
            Self::Folder(_) if cfg!(windows) && x86_64 => Some("-windows-x64.zip"),
            Self::Folder(_) if cfg!(target_os = "linux") && x86_64 => Some("-linux-x86_64.tar.gz"),
            Self::Folder(_) if cfg!(target_os = "macos") => Some("-macos-universal.tar.gz"),
            Self::App(_) => Some("-macos-universal.dmg"),
            _ => None,
        }
    }

    /// The folder an update writes to. The Windows installer asks itself for the rights it
    /// needs.
    fn folder(&self) -> Option<&Path> {
        match self {
            Self::Folder(dir) => Some(dir),
            Self::App(bundle) => bundle.parent(),
            _ => None,
        }
    }
}

/// `…/X.app` of `…/X.app/Contents/MacOS/program`.
fn app_bundle(exe: &Path) -> Option<PathBuf> {
    let macos = exe.parent()?;
    let contents = macos.parent()?;
    let app = contents.parent()?;
    let is_app = macos.file_name()? == "MacOS"
        && contents.file_name()? == "Contents"
        && app.extension()? == "app";
    is_app.then(|| app.to_path_buf())
}

/// Whether the program can create files in `dir`.
fn can_write(dir: &Path) -> bool {
    let probe = dir.join(format!(".scantailor-update-{}", std::process::id()));
    match File::create(&probe) {
        Ok(_) => {
            let _ = fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

// ---- checking ----------------------------------------------------------------------------------

/// A release newer than this program.
#[derive(Clone, Debug)]
pub struct Release {
    pub version: Version,
    /// Its page on GitHub, with its notes and its downloads.
    pub page: String,
    /// The download that updates this installation, or why the user updates it by hand.
    pub download: Result<Download, Manual>,
}

/// A file of a release.
#[derive(Clone, Debug)]
pub struct Download {
    name: String,
    url: String,
    size: u64,
    /// Its checksum, as GitHub gives it: `sha256:<hex>`.
    digest: Option<String>,
    /// The checksums of the files of the release (`SHA256SUMS.txt`), when GitHub gives none.
    sums_url: Option<String>,
    install: Install,
}

/// A release, as the API of GitHub describes it.
#[derive(Deserialize)]
struct GitHubRelease {
    tag_name: String,
    html_url: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<GitHubAsset>,
}

#[derive(Deserialize)]
struct GitHubAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
    #[serde(default)]
    digest: Option<String>,
}

/// The version of a tag: `0.2.0` of `v0.2.0`.
fn tag_version(tag: &str) -> Option<Version> {
    Version::parse(tag.strip_prefix('v').unwrap_or(tag)).ok()
}

/// The newest of `releases` that is newer than `current`: a stable one, or a pre-release too
/// when `current` is one; with its download for `install`.
fn choose(releases: Vec<GitHubRelease>, current: &Version, install: &Install) -> Option<Release> {
    let (version, release) = releases
        .into_iter()
        .filter(|r| !r.draft && (!r.prerelease || !current.pre.is_empty()))
        .filter_map(|r| Some((tag_version(&r.tag_name)?, r)))
        .filter(|(v, _)| v > current)
        .max_by(|a, b| a.0.cmp(&b.0))?;
    let download = match install {
        Install::Manual(why) => Err(why.clone()),
        _ => install
            .download_suffix()
            .and_then(|suffix| release.assets.iter().find(|a| a.name.ends_with(suffix)))
            .filter(|a| plain_file_name(&a.name))
            .map(|a| Download {
                name: a.name.clone(),
                url: a.browser_download_url.clone(),
                size: a.size,
                digest: a.digest.clone(),
                sums_url: release
                    .assets
                    .iter()
                    .find(|s| s.name == "SHA256SUMS.txt")
                    .map(|s| s.browser_download_url.clone()),
                install: install.clone(),
            })
            .ok_or(Manual::NoDownload),
    };
    Some(Release {
        version,
        page: release.html_url,
        download,
    })
}

/// Whether `name` is a file name the downloads may have: no folders, nothing unusual.
fn plain_file_name(name: &str) -> bool {
    !name.starts_with('.')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '+'))
}

/// The address of the list of releases. Debug builds take another one from
/// `SCANTAILOR_RELEASES_URL`, to try updates with a local server.
fn releases_url() -> String {
    #[cfg(debug_assertions)]
    if let Ok(url) = std::env::var("SCANTAILOR_RELEASES_URL") {
        return url;
    }
    RELEASES_URL.to_string()
}

/// A client of HTTPS: rustls with ring, and the certificates the system trusts (with those a
/// company may add to see its traffic). The proxy, if any, comes from `HTTPS_PROXY`.
fn agent(timeout: Option<Duration>) -> ureq::Agent {
    // rustls deprecates ring for its lack of post-quantum key exchange, which downloads that are
    // public and checked against their SHA-256 do without; aws-lc-rs, which has it, needs CMake
    // (and NASM on Windows) to build.
    #[allow(deprecated)]
    let crypto = rustls::crypto::ring::default_provider();
    let tls = ureq::tls::TlsConfig::builder()
        .root_certs(ureq::tls::RootCerts::PlatformVerifier)
        .unversioned_rustls_crypto_provider(Arc::new(crypto))
        .build();
    ureq::Agent::config_builder()
        .tls_config(tls)
        // The local server of SCANTAILOR_RELEASES_URL may be plain HTTP.
        .https_only(!cfg!(debug_assertions))
        .user_agent(concat!("scantailor-gui/", env!("CARGO_PKG_VERSION")))
        .timeout_global(timeout)
        .timeout_connect(Some(Duration::from_secs(20)))
        .timeout_per_read(Some(Duration::from_secs(60)))
        .build()
        .new_agent()
}

/// Asks GitHub for a release newer than this program. Blocks: for a thread.
pub fn check(install: &Install) -> anyhow::Result<Option<Release>> {
    let text = agent(Some(CHECK_TIMEOUT))
        .get(releases_url())
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .call()?
        .body_mut()
        .read_to_string()?;
    let releases: Vec<GitHubRelease> =
        serde_json::from_str(&text).context("unexpected answer from GitHub")?;
    let mut release = choose(releases, &current_version(), install);
    if let Some(r) = &mut release
        && r.download.is_ok()
        && let Some(dir) = install.folder()
        && !can_write(dir)
    {
        r.download = Err(Manual::ReadOnly(dir.to_path_buf()));
    }
    Ok(release)
}

// ---- downloading -------------------------------------------------------------------------------

/// How far a download is.
#[derive(Default)]
pub struct Progress {
    done: AtomicU64,
    /// 0 when unknown.
    total: AtomicU64,
    /// Downloaded: the update is being prepared.
    preparing: AtomicBool,
    cancel: AtomicBool,
}

impl Progress {
    /// The bytes downloaded and to download (0 when unknown).
    pub fn bytes(&self) -> (u64, u64) {
        (self.done.load(Relaxed), self.total.load(Relaxed))
    }

    pub fn preparing(&self) -> bool {
        self.preparing.load(Relaxed)
    }
}

/// The error of a download the user cancelled.
#[derive(Debug)]
struct Cancelled;

impl fmt::Display for Cancelled {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("cancelled")
    }
}

impl std::error::Error for Cancelled {}

/// An update downloaded, checked and ready to install.
#[derive(Debug)]
pub struct Staged {
    pub version: Version,
    install: Install,
    /// The installer, the folder of the new files, or the new application.
    path: PathBuf,
}

/// Where updates are downloaded and prepared: a folder of the user, since a shared one (`/tmp`)
/// would let another user change a download after it was checked.
fn downloads_dir() -> PathBuf {
    #[cfg(target_os = "linux")]
    if let Some(cache) = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::home_dir().map(|h| h.join(".cache")))
    {
        return cache.join("scantailor-update");
    }
    std::env::temp_dir().join("scantailor-update")
}

/// A number for the files of one download, which a download cancelled earlier must not touch.
fn next_job() -> String {
    static JOBS: AtomicU32 = AtomicU32::new(0);
    format!("{}-{}", std::process::id(), JOBS.fetch_add(1, Relaxed))
}

/// Downloads the update of `release`, checks it and prepares it. Blocks: for a thread, which
/// `repaint` tells of its progress.
pub fn fetch(release: &Release, progress: &Progress, repaint: &dyn Fn()) -> anyhow::Result<Staged> {
    let download = release.download.as_ref().map_err(|why| anyhow!("{why}"))?;
    let dir = downloads_dir();
    fs::create_dir_all(&dir).with_context(|| format!("cannot create {}", dir.display()))?;
    let agent = agent(None);
    let sha256 = expected_sha256(&agent, download)?;
    let file = dir.join(&download.name);
    // A download of the same file that was not installed, after a Cancel in the dialog of the
    // unsaved changes, say.
    let downloaded = file.is_file() && sha256_of(&file).is_ok_and(|s| s == sha256);
    if !downloaded {
        get(&agent, download, &file, &sha256, progress, repaint)?;
    }
    progress.preparing.store(true, Relaxed);
    repaint();
    let job = dir.join(format!("{}-{}", release.version, next_job()));
    let path = match &download.install {
        Install::Setup(_) => file,
        Install::Folder(_) => {
            unpack(&file, &job)?;
            job
        }
        Install::App(_) => app_of_disk_image(&file, &job)?,
        Install::Manual(why) => bail!("{why}"),
    };
    Ok(Staged {
        version: release.version.clone(),
        install: download.install.clone(),
        path,
    })
}

/// The SHA-256 the download must have: the one GitHub gives, or else the one of the list of
/// checksums of the release.
fn expected_sha256(agent: &ureq::Agent, d: &Download) -> anyhow::Result<[u8; 32]> {
    if let Some(hex) = d.digest.as_deref().and_then(|s| s.strip_prefix("sha256:")) {
        return parse_sha256(hex).ok_or_else(|| anyhow!("bad checksum from GitHub: {hex}"));
    }
    let no_sum = || {
        anyhow!(
            "{}",
            tr!("The release has no checksum for {file}.", file = d.name)
        )
    };
    let url = d.sums_url.as_deref().ok_or_else(no_sum)?;
    let list = agent.get(url).call()?.body_mut().read_to_string()?;
    sum_in(&list, &d.name).ok_or_else(no_sum)
}

/// The SHA-256 of `name` in a list of checksums, as `sha256sum` writes it.
fn sum_in(list: &str, name: &str) -> Option<[u8; 32]> {
    list.lines().find_map(|line| {
        let (hash, file) = line.trim_end().split_once(char::is_whitespace)?;
        let file = file.trim_start();
        // `*name`: a file read in binary mode.
        let file = file.strip_prefix('*').unwrap_or(file);
        if file == name {
            parse_sha256(hash)
        } else {
            None
        }
    })
}

fn parse_sha256(hex: &str) -> Option<[u8; 32]> {
    let hex = hex.trim().as_bytes();
    if hex.len() != 64 || !hex.iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    let mut out = [0; 32];
    for (byte, pair) in out.iter_mut().zip(hex.chunks(2)) {
        *byte = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
    }
    Some(out)
}

fn sha256_of(path: &Path) -> io::Result<[u8; 32]> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0; 1 << 16];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            return Ok(hasher.finalize().into());
        }
        hasher.update(&buf[..n]);
    }
}

/// Downloads `d` to `to`, if its SHA-256 is `sha256`.
fn get(
    agent: &ureq::Agent,
    d: &Download,
    to: &Path,
    sha256: &[u8; 32],
    progress: &Progress,
    repaint: &dyn Fn(),
) -> anyhow::Result<()> {
    let part = to.with_file_name(format!("{}.{}.part", d.name, next_job()));
    let result = (|| -> anyhow::Result<()> {
        let response = agent.get(&d.url).call()?;
        let total = response.body().content_length().unwrap_or(d.size);
        progress.total.store(total, Relaxed);
        // GitHub gives the size of the file: no more than that.
        let limit = if d.size > 0 { d.size } else { 1 << 30 };
        let mut body = response
            .into_body()
            .into_with_config()
            .limit(limit)
            .reader();
        let mut file = File::create(&part)?;
        let mut hasher = Sha256::new();
        let mut buf = vec![0; 1 << 16];
        let mut shown = Instant::now();
        loop {
            if progress.cancel.load(Relaxed) {
                return Err(Cancelled.into());
            }
            let n = body.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            file.write_all(&buf[..n])?;
            progress.done.fetch_add(n as u64, Relaxed);
            if shown.elapsed() > Duration::from_millis(100) {
                repaint();
                shown = Instant::now();
            }
        }
        file.sync_all()?;
        drop(file);
        let got: [u8; 32] = hasher.finalize().into();
        ensure!(
            got == *sha256,
            "{}",
            tr!("The download is damaged: its checksum is not the one of the release.")
        );
        fs::rename(&part, to)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&part);
    }
    result
}

// ---- preparing ---------------------------------------------------------------------------------

/// The name of the file of an entry of an archive of a release, `<folder>/<name>`: the files of
/// the release. Other entries are left out.
fn file_of_release(path: &Path) -> Option<&std::ffi::OsStr> {
    let mut c = path.components();
    match (c.next(), c.next(), c.next()) {
        (Some(Component::Normal(_)), Some(Component::Normal(name)), None) => Some(name),
        _ => None,
    }
}

/// Unpacks the files of a release (the zip, or the tarball) into the new folder `into`.
fn unpack(archive: &Path, into: &Path) -> anyhow::Result<()> {
    fs::create_dir_all(into)?;
    unpack_files(archive, into).with_context(|| format!("cannot unpack {}", archive.display()))?;
    ensure!(
        into.join(program_name()).is_file(),
        "{} has no {}",
        archive.display(),
        program_name()
    );
    Ok(())
}

#[cfg(windows)]
fn unpack_files(archive: &Path, into: &Path) -> anyhow::Result<()> {
    let mut zip = zip::ZipArchive::new(BufReader::new(File::open(archive)?))?;
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i)?;
        if !entry.is_file() {
            continue;
        }
        let Some(path) = entry.enclosed_name() else {
            continue;
        };
        if let Some(name) = file_of_release(&path) {
            io::copy(&mut entry, &mut File::create(into.join(name))?)?;
        }
    }
    Ok(())
}

#[cfg(unix)]
fn unpack_files(archive: &Path, into: &Path) -> anyhow::Result<()> {
    let gz = flate2::read::GzDecoder::new(BufReader::new(File::open(archive)?));
    let mut tar = tar::Archive::new(gz);
    for entry in tar.entries()? {
        let mut entry = entry?;
        if !entry.header().entry_type().is_file() {
            continue;
        }
        let path = entry.path()?.into_owned();
        if let Some(name) = file_of_release(&path) {
            // With its permissions: the programs stay executable.
            entry.unpack(into.join(name))?;
        }
    }
    Ok(())
}

/// Copies the application out of the disk image `dmg` into the new folder `into`.
#[cfg(target_os = "macos")]
fn app_of_disk_image(dmg: &Path, into: &Path) -> anyhow::Result<PathBuf> {
    let volume = into.join("volume");
    fs::create_dir_all(&volume)?;
    run(Command::new("/usr/bin/hdiutil")
        .args([
            "attach",
            "-nobrowse",
            "-readonly",
            "-noautoopen",
            "-mountpoint",
        ])
        .arg(&volume)
        .arg(dmg))?;
    let copied = (|| {
        let app = fs::read_dir(&volume)?
            .filter_map(Result::ok)
            .map(|e| e.path())
            .find(|p| p.extension().is_some_and(|e| e == "app") && p.is_dir())
            .ok_or_else(|| anyhow!("{} has no application", dmg.display()))?;
        let to = into.join(app.file_name().unwrap_or_default());
        run(Command::new("/usr/bin/ditto").arg(&app).arg(&to))?;
        Ok(to)
    })();
    if run(Command::new("/usr/bin/hdiutil").arg("detach").arg(&volume)).is_err() {
        let _ = run(Command::new("/usr/bin/hdiutil")
            .args(["detach", "-force"])
            .arg(&volume));
    }
    copied
}

#[cfg(not(target_os = "macos"))]
fn app_of_disk_image(dmg: &Path, _into: &Path) -> anyhow::Result<PathBuf> {
    bail!("{}: disk images are for macOS", dmg.display())
}

#[cfg(target_os = "macos")]
fn run(command: &mut Command) -> anyhow::Result<()> {
    let program = command.get_program().to_string_lossy().into_owned();
    let out = command
        .output()
        .with_context(|| format!("cannot run {program}"))?;
    ensure!(
        out.status.success(),
        "{program} failed: {}",
        String::from_utf8_lossy(&out.stderr).trim()
    );
    Ok(())
}

// ---- installing --------------------------------------------------------------------------------

/// What starts the new version once the program has closed.
#[derive(Debug)]
pub enum Restart {
    /// The installer of the new version, which starts it when done.
    Installer(PathBuf),
    /// The new program, in the place of this one.
    Program(PathBuf),
    /// The new macOS application, in the place of this one.
    App(PathBuf),
}

/// Installs an update, as far as it can be while the program runs: the files of a folder and
/// the application are replaced now, the installer runs once the program has closed. Returns
/// what starts the new version.
pub fn install(staged: &Staged) -> anyhow::Result<Restart> {
    match &staged.install {
        Install::Setup(_) => Ok(Restart::Installer(staged.path.clone())),
        Install::Folder(dir) => {
            replace_files(dir, &staged.path)?;
            Ok(Restart::Program(dir.join(program_name())))
        }
        Install::App(bundle) => {
            replace_app(bundle, &staged.path)?;
            Ok(Restart::App(bundle.clone()))
        }
        Install::Manual(why) => bail!("{why}"),
    }
}

/// `name.suffix`.
fn suffixed(name: &std::ffi::OsStr, suffix: &str) -> OsString {
    let mut s = name.to_os_string();
    s.push(".");
    s.push(suffix);
    s
}

/// A name in `dir` for the old file `name`: `name.update-old`, or `name.update-old-1`… when a
/// file of an earlier update is still there (a program still running on Windows).
fn old_name(dir: &Path, name: &std::ffi::OsStr) -> PathBuf {
    for n in 0.. {
        let suffix = if n == 0 {
            OLD.to_string()
        } else {
            format!("{OLD}-{n}")
        };
        let path = dir.join(suffixed(name, &suffix));
        if !path.exists() || fs::remove_file(&path).is_ok() {
            return path;
        }
    }
    unreachable!()
}

/// Puts the files of the folder `new` into `dir`, in the place of those of the same names.
fn replace_files(dir: &Path, new: &Path) -> anyhow::Result<()> {
    let mut names: Vec<OsString> = fs::read_dir(new)?
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .map(|e| e.file_name())
        .collect();
    names.sort();

    // First a copy of each next to the file it replaces: what fails then (a folder the user
    // cannot write to, a full disk) has changed nothing yet.
    let copies: Vec<PathBuf> = names.iter().map(|n| dir.join(suffixed(n, NEW))).collect();
    let copied = names
        .iter()
        .zip(&copies)
        .try_for_each(|(name, copy)| fs::copy(new.join(name), copy).map(drop));
    if let Err(e) = copied {
        for copy in &copies {
            let _ = fs::remove_file(copy);
        }
        return Err(e).with_context(|| {
            tr!(
                "ScanTailor cannot write to {folder}.",
                folder = dir.display()
            )
        });
    }

    // Then each old file aside and the new one in its place.
    let mut moved: Vec<(PathBuf, Option<PathBuf>)> = Vec::new();
    let mut result = Ok(());
    for (name, copy) in names.iter().zip(&copies) {
        let target = dir.join(name);
        let old = target.exists().then(|| old_name(dir, name));
        if let Some(old) = &old
            && let Err(e) = fs::rename(&target, old)
        {
            result = Err(e).with_context(|| format!("cannot rename {}", target.display()));
            break;
        }
        if let Err(e) = fs::rename(copy, &target) {
            if let Some(old) = &old {
                let _ = fs::rename(old, &target);
            }
            result = Err(e).with_context(|| format!("cannot replace {}", target.display()));
            break;
        }
        moved.push((target, old));
    }
    if result.is_err() {
        // Back to the old files.
        for (target, old) in moved.iter().rev() {
            match old {
                Some(old) => {
                    let _ = fs::remove_file(target);
                    let _ = fs::rename(old, target);
                }
                None => {
                    let _ = fs::remove_file(target);
                }
            }
        }
        for copy in &copies {
            let _ = fs::remove_file(copy);
        }
        return result;
    }
    // The old files are deleted now, or at the next start when they are still in use.
    for old in moved.into_iter().filter_map(|(_, old)| old) {
        let _ = fs::remove_file(old);
    }
    Ok(())
}

/// Puts the application `new` in the place of `bundle`.
#[cfg(target_os = "macos")]
fn replace_app(bundle: &Path, new: &Path) -> anyhow::Result<()> {
    let (Some(dir), Some(name)) = (bundle.parent(), bundle.file_name()) else {
        bail!("{} is not an application", bundle.display());
    };
    let hidden = |suffix| {
        let mut s = OsString::from(".");
        s.push(suffixed(name, suffix));
        dir.join(s)
    };
    let (copy, old) = (hidden(NEW), hidden(OLD));
    for p in [&copy, &old] {
        if p.exists() {
            fs::remove_dir_all(p)?;
        }
    }
    // A copy next to the application first, then a swap of the two.
    run(Command::new("/usr/bin/ditto").arg(new).arg(&copy)).with_context(|| {
        tr!(
            "ScanTailor cannot write to {folder}.",
            folder = dir.display()
        )
    })?;
    if let Err(e) = fs::rename(bundle, &old) {
        let _ = fs::remove_dir_all(&copy);
        return Err(e).with_context(|| format!("cannot rename {}", bundle.display()));
    }
    if let Err(e) = fs::rename(&copy, bundle) {
        let _ = fs::rename(&old, bundle);
        let _ = fs::remove_dir_all(&copy);
        return Err(e).with_context(|| format!("cannot replace {}", bundle.display()));
    }
    let _ = fs::remove_dir_all(&old);
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn replace_app(bundle: &Path, _new: &Path) -> anyhow::Result<()> {
    bail!("{}: applications are for macOS", bundle.display())
}

/// The restart an update asked for.
static RESTART: Mutex<Option<Restart>> = Mutex::new(None);

/// Starts the new version with [`restart`] once the window is closed.
pub fn restart_after_exit(restart: Restart) {
    *RESTART.lock().unwrap_or_else(|e| e.into_inner()) = Some(restart);
}

/// Starts the new version, if an update asked for it. `main` calls it once the window is
/// closed: then the settings are saved, which the new version reads (the project to open).
pub fn restart() -> io::Result<()> {
    let restart = RESTART.lock().unwrap_or_else(|e| e.into_inner()).take();
    let mut command = match restart {
        None => return Ok(()),
        Some(Restart::Installer(setup)) => {
            let mut c = Command::new(&setup);
            c.args(INSTALLER_ARGS);
            c.arg(format!("/LOG={}", setup.with_extension("log").display()));
            c
        }
        Some(Restart::Program(program)) => Command::new(program),
        Some(Restart::App(bundle)) => {
            // -n: a new instance, while this one quits.
            let mut c = Command::new("/usr/bin/open");
            c.arg("-n").arg(bundle);
            c
        }
    };
    command.spawn().map(drop)
}

/// Deletes, on a thread, what updates left: the old files still in use when they were replaced,
/// the copies of an update that did not finish, and the downloads of earlier updates.
pub fn clean_up(install: &Install) {
    if matches!(install, Install::Manual(_)) {
        return;
    }
    let install = install.clone();
    let spawned = std::thread::Builder::new()
        .name("update clean-up".into())
        .spawn(move || {
            // The program that installed the update may still be closing.
            for wait in [0, 5] {
                std::thread::sleep(Duration::from_secs(wait));
                if clean_up_now(&install) {
                    break;
                }
            }
        });
    if let Err(e) = spawned {
        log::warn!("cannot clean up after the updates: {e}");
    }
}

/// Whether the file `name` of `install`'s folder is left by an update.
fn is_leftover(install: &Install, name: &str) -> bool {
    match install {
        Install::Folder(_) => {
            name.ends_with(&format!(".{NEW}")) || name.contains(&format!(".{OLD}"))
        }
        Install::App(bundle) => {
            let app = bundle.file_name().unwrap_or_default().to_string_lossy();
            name == format!(".{app}.{NEW}") || name == format!(".{app}.{OLD}")
        }
        _ => false,
    }
}

/// Returns whether the leftovers of the folder of the program are all deleted.
fn clean_up_now(install: &Install) -> bool {
    let mut clean = true;
    if let Some(dir) = install.folder()
        && let Ok(entries) = fs::read_dir(dir)
    {
        for e in entries.filter_map(Result::ok) {
            if !is_leftover(install, &e.file_name().to_string_lossy()) {
                continue;
            }
            let path = e.path();
            let removed = if path.is_dir() {
                fs::remove_dir_all(&path)
            } else {
                fs::remove_file(&path)
            };
            if let Err(err) = removed {
                log::debug!("cannot delete {} yet: {err}", path.display());
                clean = false;
            }
        }
    }
    // The downloads of more than an hour ago: those of now may be another window's.
    if let Ok(entries) = fs::read_dir(downloads_dir()) {
        for e in entries.filter_map(Result::ok) {
            let age = e
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.elapsed().ok());
            if age.is_some_and(|a| a > Duration::from_secs(3600)) {
                let path = e.path();
                let _ = if path.is_dir() {
                    fs::remove_dir_all(&path)
                } else {
                    fs::remove_file(&path)
                };
            }
        }
    }
    clean
}

// ---- for the window ----------------------------------------------------------------------------

/// The updates, seen from the window: a check or a download, on a thread of its own.
pub struct Updater {
    install: Install,
    task: Option<Task>,
}

enum Task {
    Check {
        /// Asked for from the menu: its answer is always shown.
        manual: bool,
        reply: Receiver<anyhow::Result<Option<Release>>>,
    },
    Fetch {
        version: Version,
        progress: Arc<Progress>,
        reply: Receiver<anyhow::Result<Staged>>,
    },
}

/// What happened to the task of an [`Updater`].
pub enum Event {
    /// The answer of a check: the newer release, if any; `manual` when asked for from the menu.
    Checked {
        manual: bool,
        result: Result<Option<Release>, String>,
    },
    /// The update is downloaded and ready to install.
    Ready(Staged),
    /// The download failed: why; `None` when cancelled.
    Failed(Option<String>),
}

impl Updater {
    pub fn new() -> Self {
        Self {
            install: Install::detect(),
            task: None,
        }
    }

    pub fn install(&self) -> &Install {
        &self.install
    }

    /// Asks GitHub for a newer release, unless a check runs already (which is then `manual` if
    /// this one is) or an update is downloading.
    pub fn check(&mut self, ctx: &egui::Context, manual: bool) {
        match &mut self.task {
            Some(Task::Check { manual: m, .. }) => *m |= manual,
            Some(Task::Fetch { .. }) => {}
            None => {
                let (tx, reply) = mpsc::channel();
                let (install, ctx) = (self.install.clone(), ctx.clone());
                let spawned = std::thread::Builder::new()
                    .name("update check".into())
                    .spawn(move || {
                        let _ = tx.send(check(&install));
                        ctx.request_repaint();
                    });
                match spawned {
                    Ok(_) => self.task = Some(Task::Check { manual, reply }),
                    Err(e) => log::warn!("cannot check for updates: {e}"),
                }
            }
        }
    }

    pub fn checking(&self) -> bool {
        matches!(self.task, Some(Task::Check { .. }))
    }

    /// Downloads and prepares the update of `release`.
    pub fn fetch(&mut self, ctx: &egui::Context, release: Release) {
        let (tx, reply) = mpsc::channel();
        let progress = Arc::new(Progress::default());
        let version = release.version.clone();
        let (p, ctx) = (progress.clone(), ctx.clone());
        let spawned = std::thread::Builder::new()
            .name("update download".into())
            .spawn(move || {
                let repaint = || ctx.request_repaint();
                let _ = tx.send(fetch(&release, &p, &repaint));
                ctx.request_repaint();
            });
        match spawned {
            Ok(_) => {
                self.task = Some(Task::Fetch {
                    version,
                    progress,
                    reply,
                })
            }
            Err(e) => log::warn!("cannot download the update: {e}"),
        }
    }

    /// The update downloading: its version and progress.
    pub fn fetching(&self) -> Option<(&Version, &Progress)> {
        match &self.task {
            Some(Task::Fetch {
                version, progress, ..
            }) => Some((version, progress)),
            _ => None,
        }
    }

    /// Stops the check or the download. The thread may take a moment to see it: its files have
    /// names of their own.
    pub fn cancel(&mut self) {
        if let Some(Task::Fetch { progress, .. }) = &self.task {
            progress.cancel.store(true, Relaxed);
        }
        self.task = None;
    }

    /// What happened to the task, once it is done.
    pub fn poll(&mut self) -> Option<Event> {
        let event = match self.task.as_ref()? {
            Task::Check { manual, reply } => {
                let result = match reply.try_recv() {
                    Ok(r) => r.map_err(|e| format!("{e:#}")),
                    Err(TryRecvError::Empty) => return None,
                    Err(TryRecvError::Disconnected) => Err("the check stopped".into()),
                };
                Event::Checked {
                    manual: *manual,
                    result,
                }
            }
            Task::Fetch { reply, .. } => match reply.try_recv() {
                Ok(Ok(staged)) => Event::Ready(staged),
                Ok(Err(e)) if e.is::<Cancelled>() => Event::Failed(None),
                Ok(Err(e)) => Event::Failed(Some(format!("{e:#}"))),
                Err(TryRecvError::Empty) => return None,
                Err(TryRecvError::Disconnected) => {
                    Event::Failed(Some("the download stopped".into()))
                }
            },
        };
        self.task = None;
        Some(event)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A list of releases as GitHub gives it (trimmed).
    const RELEASES: &str = r#"[
      {"tag_name": "v0.3.0-beta.1", "html_url": "https://example.com/v0.3.0-beta.1",
       "draft": false, "prerelease": true, "assets": []},
      {"tag_name": "v0.2.0", "html_url": "https://example.com/v0.2.0", "draft": false,
       "prerelease": false, "body": "notes", "assets": [
        {"name": "ScanTailorRust-0.2.0-windows-x64-setup.exe", "size": 10,
         "browser_download_url": "https://example.com/setup.exe",
         "digest": "sha256:0000000000000000000000000000000000000000000000000000000000000001"},
        {"name": "ScanTailorRust-0.2.0-windows-x64.zip", "size": 20,
         "browser_download_url": "https://example.com/win.zip", "digest": null},
        {"name": "ScanTailorRust-0.2.0-linux-x86_64.tar.gz", "size": 30,
         "browser_download_url": "https://example.com/linux.tar.gz"},
        {"name": "ScanTailorRust-0.2.0-macos-universal.tar.gz", "size": 40,
         "browser_download_url": "https://example.com/mac.tar.gz"},
        {"name": "ScanTailorRust-0.2.0-macos-universal.dmg", "size": 50,
         "browser_download_url": "https://example.com/mac.dmg"},
        {"name": "SHA256SUMS.txt", "size": 60, "browser_download_url": "https://example.com/sums"}
      ]},
      {"tag_name": "v0.1.5", "html_url": "https://example.com/v0.1.5", "draft": false,
       "prerelease": false, "assets": []},
      {"tag_name": "nightly", "html_url": "https://example.com/nightly", "draft": false,
       "prerelease": false, "assets": []}
    ]"#;

    fn releases() -> Vec<GitHubRelease> {
        serde_json::from_str(RELEASES).unwrap()
    }

    fn v(s: &str) -> Version {
        Version::parse(s).unwrap()
    }

    #[test]
    fn chooses_the_newest_release() {
        let folder = Install::Folder(PathBuf::from("dir"));
        let r = choose(releases(), &v("0.1.0"), &folder).unwrap();
        assert_eq!(r.version, v("0.2.0"));
        assert_eq!(r.page, "https://example.com/v0.2.0");
        // A pre-release only for a pre-release.
        let r = choose(releases(), &v("0.2.0-alpha.1"), &folder).unwrap();
        assert_eq!(r.version, v("0.3.0-beta.1"));
        assert!(choose(releases(), &v("0.2.0"), &folder).is_none());
        assert!(choose(releases(), &v("1.0.0"), &folder).is_none());

        let manual = Install::Manual(Manual::Sources);
        let r = choose(releases(), &v("0.1.0"), &manual).unwrap();
        assert_eq!(r.download.unwrap_err(), Manual::Sources);
        let r = choose(releases(), &v("0.2.0-alpha.1"), &folder).unwrap();
        assert_eq!(r.download.unwrap_err(), Manual::NoDownload);
    }

    #[test]
    fn chooses_the_download_of_the_installation() {
        let name = |install: Install| {
            choose(releases(), &v("0.1.0"), &install)
                .unwrap()
                .download
                .map(|d| d.name)
        };
        let folder = name(Install::Folder(PathBuf::from("dir")));
        if cfg!(windows) {
            assert_eq!(folder.unwrap(), "ScanTailorRust-0.2.0-windows-x64.zip");
            let setup = name(Install::Setup(PathBuf::from("dir"))).unwrap();
            assert_eq!(setup, "ScanTailorRust-0.2.0-windows-x64-setup.exe");
        } else if cfg!(target_os = "linux") {
            assert_eq!(folder.unwrap(), "ScanTailorRust-0.2.0-linux-x86_64.tar.gz");
        } else if cfg!(target_os = "macos") {
            assert_eq!(
                folder.unwrap(),
                "ScanTailorRust-0.2.0-macos-universal.tar.gz"
            );
            let app = name(Install::App(PathBuf::from(
                "/Applications/ScanTailor Rust.app",
            )));
            assert_eq!(app.unwrap(), "ScanTailorRust-0.2.0-macos-universal.dmg");
        }
        let d = choose(
            releases(),
            &v("0.1.0"),
            &Install::Setup(PathBuf::from("dir")),
        )
        .unwrap()
        .download;
        if let Ok(d) = d {
            assert_eq!(d.size, 10);
            assert!(d.digest.unwrap().starts_with("sha256:"));
            assert_eq!(d.sums_url.as_deref(), Some("https://example.com/sums"));
        }
    }

    #[test]
    fn finds_installations() {
        let app = Path::new("/Applications/ScanTailor Rust.app");
        let exe = app.join("Contents/MacOS/scantailor-gui");
        assert_eq!(app_bundle(&exe).as_deref(), Some(app));
        assert_eq!(app_bundle(Path::new("/opt/st/scantailor-gui")), None);
        assert_eq!(
            app_bundle(Path::new("/x/Contents/MacOS/scantailor-gui")),
            None
        );

        let dir = std::env::temp_dir().join(format!("st-install-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let exe = dir.join(program_name());
        assert_eq!(Install::of(&exe), Install::Folder(dir.clone()));
        File::create(dir.join("unins000.exe")).unwrap();
        let expected = if cfg!(windows) {
            Install::Setup(dir.clone())
        } else {
            Install::Folder(dir.clone())
        };
        assert_eq!(Install::of(&exe), expected);
        assert!(can_write(&dir));
        fs::remove_dir_all(&dir).unwrap();
        assert!(!can_write(&dir));
    }

    #[test]
    fn reads_checksums() {
        let sum = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
        let list = format!("{sum}  a.zip\n{}  b.tar.gz\n", "0".repeat(64));
        let parsed = sum_in(&list, "a.zip").unwrap();
        assert_eq!(parsed[0], 0xe3);
        assert_eq!(parsed[31], 0x55);
        assert_eq!(sum_in(&list, "b.tar.gz"), Some([0; 32]));
        assert_eq!(sum_in(&format!("{sum} *a.zip"), "a.zip"), Some(parsed));
        assert_eq!(sum_in(&list, "c.zip"), None);
        assert_eq!(parse_sha256(&sum[1..]), None);
        assert_eq!(parse_sha256(&format!("+{}", &sum[1..])), None);
        // The SHA-256 of nothing.
        let empty = std::env::temp_dir().join(format!("st-empty-{}", std::process::id()));
        File::create(&empty).unwrap();
        assert_eq!(sha256_of(&empty).unwrap(), parsed);
        fs::remove_file(&empty).unwrap();
    }

    #[test]
    fn names_of_downloads() {
        assert!(plain_file_name(
            "ScanTailorRust-0.2.0-windows-x64-setup.exe"
        ));
        assert!(!plain_file_name("../setup.exe"));
        assert!(!plain_file_name("a/b.zip"));
        assert!(!plain_file_name("a\\b.zip"));
        assert!(!plain_file_name(".hidden"));
        assert_eq!(
            file_of_release(Path::new("ScanTailorRust-0.2.0/scantailor-gui")),
            Some(std::ffi::OsStr::new("scantailor-gui"))
        );
        assert_eq!(file_of_release(Path::new("scantailor-gui")), None);
        assert_eq!(file_of_release(Path::new("a/b/c")), None);
        assert_eq!(file_of_release(Path::new("a/../c")), None);
    }

    /// A folder for a test, empty.
    fn test_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("st-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn replaces_files() {
        let root = test_dir("replace");
        let (dir, new) = (root.join("program"), root.join("new"));
        fs::create_dir_all(&dir).unwrap();
        fs::create_dir_all(&new).unwrap();
        fs::write(dir.join("a.exe"), "old a").unwrap();
        fs::write(dir.join("notes.txt"), "mine").unwrap();
        // A file of an earlier update, still in use.
        fs::write(dir.join("a.exe.update-old"), "older a").unwrap();
        fs::write(new.join("a.exe"), "new a").unwrap();
        fs::write(new.join("b.exe"), "new b").unwrap();

        // Open as a running program is: it cannot be deleted.
        #[cfg(windows)]
        let in_use = {
            use std::os::windows::fs::OpenOptionsExt;
            const FILE_SHARE_READ: u32 = 1;
            fs::OpenOptions::new()
                .read(true)
                .share_mode(FILE_SHARE_READ)
                .open(dir.join("a.exe.update-old"))
                .unwrap()
        };
        replace_files(&dir, &new).unwrap();
        let read = |name: &str| fs::read_to_string(dir.join(name)).unwrap();
        assert_eq!(read("a.exe"), "new a");
        assert_eq!(read("b.exe"), "new b");
        assert_eq!(read("notes.txt"), "mine");
        assert!(!dir.join("a.exe.update-new").exists());
        #[cfg(windows)]
        {
            // The file in use stays, the next old one took another name and is deleted.
            assert!(dir.join("a.exe.update-old").exists());
            assert!(!dir.join("a.exe.update-old-1").exists());
            drop(in_use);
        }

        let folder = Install::Folder(dir.clone());
        assert!(is_leftover(&folder, "a.exe.update-old"));
        assert!(is_leftover(&folder, "a.exe.update-old-1"));
        assert!(is_leftover(&folder, "a.exe.update-new"));
        assert!(!is_leftover(&folder, "a.exe"));
        assert!(clean_up_now(&folder));
        let mut left: Vec<String> = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        assert_eq!(left, ["a.exe", "b.exe", "notes.txt"]);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn leftovers_of_applications() {
        let app = Install::App(PathBuf::from("/Applications/ScanTailor Rust.app"));
        assert!(is_leftover(&app, ".ScanTailor Rust.app.update-old"));
        assert!(is_leftover(&app, ".ScanTailor Rust.app.update-new"));
        assert!(!is_leftover(&app, "Other.app.update-old"));
        assert!(!is_leftover(
            &Install::Manual(Manual::Sources),
            "a.update-old"
        ));
    }

    /// The archive of a release, as the release workflow makes it.
    #[cfg(windows)]
    fn make_archive(path: &Path, files: &[(&str, &[u8])]) {
        let mut zip = zip::ZipWriter::new(File::create(path).unwrap());
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        zip.add_directory("ScanTailorRust-0.2.0-windows-x64/", options)
            .unwrap();
        for (name, data) in files {
            zip.start_file(*name, options).unwrap();
            zip.write_all(data).unwrap();
        }
        zip.finish().unwrap();
    }

    #[cfg(unix)]
    fn make_archive(path: &Path, files: &[(&str, &[u8])]) {
        let gz = flate2::write::GzEncoder::new(File::create(path).unwrap(), Default::default());
        let mut tar = tar::Builder::new(gz);
        for (name, data) in files {
            let mut header = tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(0o755);
            header.set_cksum();
            tar.append_data(&mut header, name, *data).unwrap();
        }
        tar.into_inner().unwrap().finish().unwrap();
    }

    #[test]
    fn unpacks_releases() {
        let root = test_dir("unpack");
        let archive = root.join("release");
        let program = format!("ScanTailorRust-0.2.0/{}", program_name());
        make_archive(
            &archive,
            &[
                (&program, b"program"),
                ("ScanTailorRust-0.2.0/README.md", b"readme"),
                ("elsewhere.txt", b"left out"),
                ("ScanTailorRust-0.2.0/sub/deeper.txt", b"left out"),
            ],
        );
        let into = root.join("files");
        unpack(&archive, &into).unwrap();
        let mut names: Vec<String> = fs::read_dir(&into)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, ["README.md".to_string(), program_name()]);
        assert_eq!(fs::read(into.join(program_name())).unwrap(), b"program");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(into.join(program_name()))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o111, 0o111, "the program is executable");
        }

        // An archive without the program is refused.
        make_archive(&archive, &[("ScanTailorRust-0.2.0/README.md", b"readme")]);
        assert!(unpack(&archive, &root.join("other")).is_err());
        fs::remove_dir_all(&root).unwrap();
    }
}
