//! Asynchronous updates from the project's stable GitHub releases.
//!
//! Chosen in Settings, an update restarts MTUI at once. Found automatically, it
//! downloads in the background and waits for MTUI to close, so it never
//! interrupts a song.
use std::fs::{self, OpenOptions};
#[cfg(any(windows, target_os = "linux", test))]
use std::fs::File;
use std::io::Write;
#[cfg(any(windows, target_os = "linux", test))]
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[cfg(not(any(windows, target_os = "linux")))]
use anyhow::bail;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const RELEASES: &str = "https://api.github.com/repos/lightzgls/mtui/releases/latest";
const DOWNLOADS: &str = "https://github.com/lightzgls/mtui/releases/download/";
const MAX_PACKAGE: u64 = 64 * 1024 * 1024;
const MAX_METADATA: usize = 1024 * 1024;
const HELPER: &str = "--mtui-update-helper";
const CHECK_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);
/// After a failure, usually no network.
const RETRY_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);
/// Its age is the last automatic check; its text, the version last handed to
/// the installer.
const MARKER: &str = "update-check";

#[cfg(target_os = "linux")]
mod linux;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
enum Kind {
    Installed,
    Portable,
    Linux,
}

#[derive(Debug, Clone)]
struct Release {
    version: String,
    asset: Asset,
}

#[derive(Debug, Clone, Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
    size: u64,
    digest: Option<String>,
    state: String,
}

#[derive(Deserialize)]
struct Metadata {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<Asset>,
}

#[derive(Default)]
enum Status {
    #[default]
    Idle,
    Checking,
    Current,
    Available(Release),
    Downloading {
        version: String,
        percent: u8,
    },
    /// Downloaded automatically; installed when MTUI closes.
    Ready {
        version: String,
        package: Package,
    },
    Installing,
    Failed(String),
}

enum Event {
    Checked(Result<Option<Release>, String>),
    Progress(u8),
    Downloaded(Result<Package, String>),
}

#[derive(Default)]
pub struct State {
    status: Status,
    receiver: Option<Receiver<Event>>,
    /// When to look for a new version next, or `None` with automatic updates
    /// off.
    due: Option<Instant>,
    /// The running job was started automatically, so it reports no errors and
    /// does not restart MTUI.
    automatic: bool,
    /// A ready update the user chose to install now.
    chosen: Option<Package>,
}

#[derive(Serialize, Deserialize)]
pub struct Package {
    executable: PathBuf,
    payload: PathBuf,
    digest: String,
    size: u64,
    kind: Kind,
    parent: u32,
    /// Open MTUI again after installing. Older versions always did.
    #[serde(default = "restarts")]
    restart: bool,
}

fn restarts() -> bool {
    true
}

impl State {
    pub fn set_automatic(&mut self, enabled: bool) {
        self.due = enabled.then(Instant::now);
    }

    /// Starts whatever automatic step is due.
    pub fn tick(&mut self, now: Instant) {
        let Some(due) = self.due else { return };
        if self.automatic && matches!(self.status, Status::Available(_)) {
            self.start();
            return;
        }
        if now < due || self.receiver.is_some()
            || matches!(self.status, Status::Ready { .. } | Status::Installing)
        {
            return;
        }
        self.due = Some(now + CHECK_INTERVAL);
        let recent = marker().is_ok_and(|marker| checked_recently(&marker));
        if recent || std::env::current_exe().is_ok_and(|executable| is_build_output(&executable)) {
            return;
        }
        self.automatic = true;
        self.status = Status::Idle;
        self.start();
    }

    /// The update to install now that MTUI is closing.
    pub fn take_ready(&mut self) -> Option<Package> {
        self.due?;
        if !matches!(self.status, Status::Ready { .. }) {
            return None;
        }
        let Status::Ready { version, mut package } = std::mem::take(&mut self.status) else { return None };
        // Recorded first: an installer that keeps failing is tried once a day,
        // not at every start.
        record(&version);
        package.restart = false;
        Some(package)
    }

    pub fn label(&self) -> String {
        match &self.status {
            Status::Idle => format!("v{} · Check", env!("CARGO_PKG_VERSION")),
            Status::Checking => "Checking...".into(),
            Status::Current => "Up to date · Check again".into(),
            Status::Available(release) => format!("Update to v{}", release.version),
            Status::Downloading { percent, .. } => format!("Downloading {percent}%"),
            Status::Ready { version, .. } => format!("v{version} ready · Restart"),
            Status::Installing => "Restarting...".into(),
            Status::Failed(_) => "Try again".into(),
        }
    }

    pub fn detail(&self) -> String {
        match &self.status {
            Status::Idle => "Check for new versions and install them here.".into(),
            Status::Checking => "Checking the latest stable release...".into(),
            Status::Current => format!("MTUI {} is up to date.", env!("CARGO_PKG_VERSION")),
            Status::Available(release) => format!(
                "Install v{} and restart MTUI. Playback will stop when the download finishes.",
                release.version
            ),
            Status::Ready { version, .. } => {
                format!("v{version} installs when you close MTUI. Press Enter to restart and install it now.")
            }
            Status::Downloading { version, percent } if self.automatic => {
                format!("Downloading v{version}: {percent}%. It installs when you close MTUI.")
            }
            Status::Downloading { version, percent } => {
                format!("Downloading v{version}: {percent}%. MTUI will restart when it is ready.")
            }
            Status::Installing => "Installing the update and restarting MTUI...".into(),
            Status::Failed(reason) => reason.clone(),
        }
    }

    pub fn ready(&self) -> bool {
        matches!(self.status, Status::Ready { .. })
    }

    pub fn failed(&self) -> bool {
        matches!(self.status, Status::Failed(_))
    }

    pub fn fail(&mut self, reason: String) {
        self.status = Status::Failed(reason);
        self.receiver = None;
    }

    pub fn activate(&mut self) {
        if matches!(
            self.status,
            Status::Checking | Status::Downloading { .. } | Status::Installing
        ) {
            return;
        }
        self.automatic = false;
        if matches!(self.status, Status::Ready { .. }) {
            if let Status::Ready { package, .. } = std::mem::replace(&mut self.status, Status::Installing) {
                self.chosen = Some(package);
            }
            return;
        }
        self.start();
    }

    /// Downloads the release that was found, or looks for one.
    fn start(&mut self) {
        let release = match &self.status {
            Status::Available(release) => Some(release.clone()),
            _ => None,
        };
        let (sender, receiver) = mpsc::channel();
        self.receiver = Some(receiver);
        self.status = release
            .as_ref()
            .map_or(Status::Checking, |release| Status::Downloading {
                version: release.version.clone(),
                percent: 0,
            });
        if let Err(error) = std::thread::Builder::new()
            .name("mtui-update".into())
            .spawn(move || {
                let result = (|| -> Result<()> {
                    let executable = std::env::current_exe()?;
                    let kind = package_kind(&executable);
                    let runtime = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()?;
                    let http = client()?;
                    if release.is_none() {
                        remove_leftovers();
                    }
                    if let Some(release) = release {
                        #[cfg(target_os = "linux")]
                        linux::check_install_directory(&executable)?;
                        let result = runtime
                            .block_on(download(&http, release, executable, kind, &sender))
                            .map_err(|error| format!("Could not download the update: {error:#}"));
                        let _ = sender.send(Event::Downloaded(result));
                    } else {
                        let result = runtime
                            .block_on(latest(&http, env!("CARGO_PKG_VERSION"), kind))
                            .map_err(|error| format!("Could not check for updates: {error:#}"));
                        let _ = sender.send(Event::Checked(result));
                    }
                    Ok(())
                })();
                if let Err(error) = result {
                    let _ = sender.send(Event::Checked(Err(format!(
                        "Could not start the updater: {error:#}"
                    ))));
                }
            })
        {
            self.job_failed(format!("Could not start the updater: {error}"));
        }
    }

    fn job_failed(&mut self, reason: String) {
        if !std::mem::take(&mut self.automatic) {
            self.fail(reason);
            return;
        }
        // Nobody asked, so nobody is told. The next attempt is soon enough.
        crate::runtime::diagnostics::warn("update", &reason);
        self.status = Status::Idle;
        self.receiver = None;
        self.due = self.due.map(|_| Instant::now() + RETRY_INTERVAL);
    }

    /// Downloads finish independently of whether Settings remains open.
    pub fn poll(&mut self) -> Option<Package> {
        if let Some(package) = self.chosen.take() {
            return Some(package);
        }
        loop {
            let event = match self.receiver.as_ref()?.try_recv() {
                Ok(event) => event,
                Err(mpsc::TryRecvError::Empty) => return None,
                Err(mpsc::TryRecvError::Disconnected) => {
                    if matches!(self.status, Status::Checking | Status::Downloading { .. }) {
                        self.job_failed("The update worker stopped. Please try again.".into());
                    }
                    self.receiver = None;
                    return None;
                }
            };
            match event {
                Event::Checked(Ok(Some(release))) => self.status = Status::Available(release),
                Event::Checked(Ok(None)) => {
                    self.status = Status::Current;
                    if std::mem::take(&mut self.automatic) {
                        record("");
                    }
                }
                Event::Checked(Err(reason)) | Event::Downloaded(Err(reason)) => self.job_failed(reason),
                Event::Progress(value) => {
                    if let Status::Downloading { percent, .. } = &mut self.status {
                        *percent = value;
                    }
                }
                Event::Downloaded(Ok(package)) if self.automatic => {
                    self.automatic = false;
                    self.receiver = None;
                    if let Status::Downloading { version, .. } = &self.status {
                        self.status = Status::Ready { version: version.clone(), package };
                    }
                    return None;
                }
                Event::Downloaded(Ok(package)) => {
                    self.status = Status::Installing;
                    self.receiver = None;
                    return Some(package);
                }
            }
        }
    }
}

fn marker() -> Result<PathBuf> {
    Ok(crate::runtime::config::dir()?.join(MARKER))
}

fn record(version: &str) {
    let saved = marker().and_then(|path| {
        if let Some(directory) = path.parent() {
            fs::create_dir_all(directory)?;
        }
        Ok(fs::write(path, version)?)
    });
    if let Err(error) = saved {
        crate::runtime::diagnostics::warn("update", &format!("could not record the update check: {error:#}"));
    }
}

/// A missing, unreadable or future-dated marker all mean "check again".
fn checked_recently(marker: &Path) -> bool {
    fs::metadata(marker)
        .and_then(|metadata| metadata.modified())
        .ok()
        .and_then(|checked| checked.elapsed().ok())
        .is_some_and(|age| age < CHECK_INTERVAL)
}

/// Whether this start is the first one after an automatic update.
pub fn just_updated() -> bool {
    let Ok(marker) = marker() else { return false };
    let Ok(version) = fs::read_to_string(&marker) else { return false };
    if version.is_empty() {
        return false;
    }
    let updated = version == env!("CARGO_PKG_VERSION");
    if !updated {
        crate::runtime::diagnostics::warn("update", "the last automatic update was not installed");
    }
    // Emptied, not removed: it still says when the last check was.
    let checked = fs::metadata(&marker).and_then(|metadata| metadata.modified());
    record("");
    if let (Ok(checked), Ok(file)) = (checked, OpenOptions::new().write(true).open(&marker)) {
        let _ = file.set_modified(checked);
    }
    updated
}

/// A copy built from source must not be replaced by a release, which may lack
/// what was just built. Cargo tags the folder it builds into.
fn is_build_output(executable: &Path) -> bool {
    executable.ancestors().skip(2).take(2).any(|folder| folder.join("CACHEDIR.TAG").is_file())
}

/// Removes downloads and helpers that earlier updates left behind.
fn remove_leftovers() {
    let Ok(updates) = crate::runtime::config::dir().map(|dir| dir.join("updates")) else { return };
    remove_old_folders(&updates, CHECK_INTERVAL);
}

fn remove_old_folders(updates: &Path, age: Duration) {
    let Ok(folders) = fs::read_dir(updates) else { return };
    for folder in folders.flatten() {
        // Ours are named version-process-time. Leave anything else alone.
        let ours = folder.file_name().to_str().is_some_and(|name| {
            let mut parts = name.split('-');
            parts.next().and_then(version).is_some()
                && parts.clone().count() == 2
                && parts.all(|part| part.bytes().all(|byte| byte.is_ascii_digit()))
        });
        let old = folder.metadata().and_then(|metadata| metadata.modified())
            .ok()
            .and_then(|modified| modified.elapsed().ok())
            .is_some_and(|elapsed| elapsed >= age);
        if ours && old && folder.file_type().is_ok_and(|kind| kind.is_dir()) {
            let _ = fs::remove_dir_all(folder.path());
        }
    }
}

fn package_kind(executable: &Path) -> Kind {
    if cfg!(target_os = "linux") {
        Kind::Linux
    } else if executable
        .parent()
        .is_some_and(|dir| dir.join("unins000.exe").is_file())
    {
        Kind::Installed
    } else {
        Kind::Portable
    }
}

fn version(text: &str) -> Option<[u64; 3]> {
    let mut parts = text.strip_prefix('v').unwrap_or(text).split('.');
    let mut result = [0; 3];
    for part in &mut result {
        let text = parts.next()?;
        if text.is_empty()
            || !text.bytes().all(|byte| byte.is_ascii_digit())
            || (text.len() > 1 && text.starts_with('0'))
        {
            return None;
        }
        *part = text.parse().ok()?;
    }
    parts.next().is_none().then_some(result)
}

fn select_release(raw: &[u8], current: &str, kind: Kind) -> Result<Option<Release>> {
    let metadata: Metadata = serde_json::from_slice(raw).context("invalid release response")?;
    ensure!(
        !metadata.draft && !metadata.prerelease,
        "this is not a stable release"
    );
    let remote = version(&metadata.tag_name).context("invalid release version")?;
    if remote <= version(current).context("invalid installed version")? {
        return Ok(None);
    }
    let release_version = metadata
        .tag_name
        .strip_prefix('v')
        .context("invalid release tag")?;
    let name = match kind {
        Kind::Installed => format!("MTUI-{release_version}-Setup-x64.exe"),
        Kind::Portable => format!("MTUI-{release_version}-windows-x64-portable.exe"),
        Kind::Linux => format!("MTUI-{release_version}-linux-x64.tar.gz"),
    };
    let asset = metadata
        .assets
        .into_iter()
        .find(|asset| asset.name == name)
        .context("the update for this platform is not available yet; try again shortly")?;
    ensure!(
        asset.state == "uploaded" && asset.size > 0 && asset.size <= MAX_PACKAGE,
        "invalid update size or upload state"
    );
    ensure!(
        asset.browser_download_url == format!("{DOWNLOADS}{}/{name}", metadata.tag_name),
        "unexpected update download address"
    );
    checksum(
        asset
            .digest
            .as_deref()
            .context("the release has no checksum")?,
    )?;
    Ok(Some(Release {
        version: release_version.into(),
        asset,
    }))
}

fn checksum(digest: &str) -> Result<&str> {
    let value = digest
        .strip_prefix("sha256:")
        .context("unsupported update checksum")?;
    ensure!(
        value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit()),
        "invalid update checksum"
    );
    Ok(value)
}

fn client() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .https_only(true)
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(180))
        .user_agent(concat!("MTUI/", env!("CARGO_PKG_VERSION")))
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= 5 {
                return attempt.error("too many download redirects");
            }
            if attempt.url().scheme() == "https"
                && matches!(
                    attempt.url().host_str(),
                    Some(
                        "github.com"
                            | "release-assets.githubusercontent.com"
                            | "objects.githubusercontent.com"
                    )
                )
            {
                attempt.follow()
            } else {
                attempt.error("unexpected update redirect")
            }
        }))
        .build()?)
}

async fn latest(http: &reqwest::Client, current: &str, kind: Kind) -> Result<Option<Release>> {
    let mut response = http
        .get(RELEASES)
        .header("Accept", "application/vnd.github+json")
        .send()
        .await?
        .error_for_status()?;
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(
            body.len() + chunk.len() <= MAX_METADATA,
            "release response is too large"
        );
        body.extend_from_slice(&chunk);
    }
    select_release(&body, current, kind)
}

async fn download(
    http: &reqwest::Client,
    release: Release,
    executable: PathBuf,
    kind: Kind,
    sender: &Sender<Event>,
) -> Result<Package> {
    let directory = crate::runtime::config::dir()?.join("updates").join(format!(
        "{}-{}-{}",
        release.version,
        std::process::id(),
        nonce()
    ));
    fs::create_dir_all(&directory)?;
    let payload = directory.join(&release.asset.name);
    let result = async {
        let mut response = http
            .get(&release.asset.browser_download_url)
            .send()
            .await?
            .error_for_status()?;
        if let Some(length) = response.content_length() {
            ensure!(
                length == release.asset.size,
                "update download size does not match the release"
            );
        }
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&payload)?;
        let mut hash = Sha256::new();
        let mut written = 0;
        let mut progress = 0;
        while let Some(chunk) = response.chunk().await? {
            written += chunk.len() as u64;
            ensure!(
                written <= release.asset.size,
                "update download exceeds its expected size"
            );
            file.write_all(&chunk)?;
            hash.update(&chunk);
            let percent = (written * 100 / release.asset.size) as u8;
            if percent != progress {
                progress = percent;
                let _ = sender.send(Event::Progress(percent));
            }
        }
        file.sync_all()?;
        let digest = release.asset.digest.context("missing update checksum")?;
        ensure!(
            written == release.asset.size
                && format!("{:x}", hash.finalize()).eq_ignore_ascii_case(checksum(&digest)?),
            "update verification failed; the download was discarded"
        );
        Ok(Package {
            executable,
            payload: payload.clone(),
            digest,
            size: written,
            kind,
            parent: std::process::id(),
            restart: true,
        })
    }
    .await;
    if result.is_err() {
        let _ = fs::remove_file(&payload);
        let _ = fs::remove_dir(&directory);
    }
    result
}

fn nonce() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
}

#[cfg(any(windows, test))]
fn verify(package: &Package) -> Result<()> {
    verify_at(package, &package.payload)
}

#[cfg(any(windows, target_os = "linux", test))]
fn verify_at(package: &Package, payload: &Path) -> Result<()> {
    let mut file = File::open(payload)?;
    ensure!(
        file.metadata()?.len() == package.size && package.size <= MAX_PACKAGE,
        "update size changed"
    );
    let mut magic = [0; 2];
    file.read_exact(&mut magic)?;
    if package.kind == Kind::Linux {
        ensure!(magic == [0x1f, 0x8b], "the update is not a gzip archive");
    } else {
        ensure!(&magic == b"MZ", "the update is not a Windows executable");
    }
    let mut hash = Sha256::new();
    hash.update(magic);
    let mut buffer = [0; 64 * 1024];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hash.update(&buffer[..count]);
    }
    ensure!(
        format!("{:x}", hash.finalize()).eq_ignore_ascii_case(checksum(&package.digest)?),
        "update checksum changed"
    );
    Ok(())
}

#[cfg(windows)]
pub fn prepare_restart(package: Package) -> Result<()> {
    use std::os::windows::process::CommandExt;
    verify(&package)?;
    let directory = package
        .payload
        .parent()
        .context("missing update directory")?;
    let helper = directory.join("update-helper.exe");
    let manifest = directory.join("pending-update.json");
    fs::copy(&package.executable, &helper).context("could not prepare the update helper")?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&manifest)?;
    file.write_all(&serde_json::to_vec(&package)?)?;
    file.sync_all()?;
    std::process::Command::new(helper)
        .arg(HELPER)
        .arg(manifest)
        .creation_flags(0x0800_0000)
        .spawn()
        .context("could not launch the updater")?;
    Ok(())
}

#[cfg(target_os = "linux")]
pub fn prepare_restart(package: Package) -> Result<()> {
    linux::prepare_restart(package)
}

#[cfg(not(any(windows, target_os = "linux")))]
pub fn prepare_restart(_: Package) -> Result<()> {
    bail!("in-app installation is available on Windows and Linux")
}

pub fn helper_requested() -> bool {
    std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new(HELPER))
}

#[cfg(windows)]
pub fn run_helper() -> Result<()> {
    let package = read_manifest()?;
    if package.restart {
        return install(&package);
    }
    // MTUI is closed and nobody is waiting, so a failure belongs in the log.
    // The previous version is still in place and tries again tomorrow.
    if let Err(error) = install(&package) {
        crate::runtime::diagnostics::init();
        crate::runtime::diagnostics::error("update", &format!("could not install the update: {error:#}"));
    }
    Ok(())
}

#[cfg(windows)]
fn read_manifest() -> Result<Package> {
    let manifest = std::env::args_os()
        .nth(2)
        .map(PathBuf::from)
        .context("missing update manifest")?;
    let directory = std::env::current_exe()?
        .parent()
        .context("missing helper directory")?
        .to_path_buf();
    ensure!(
        manifest == directory.join("pending-update.json"),
        "invalid update manifest location"
    );
    let raw = fs::read(&manifest)?;
    ensure!(raw.len() <= 16 * 1024, "invalid update manifest size");
    let package: Package = serde_json::from_slice(&raw)?;
    ensure!(
        package.payload.parent() == Some(directory.as_path())
            && package.executable.is_absolute()
            && package_kind(&package.executable) == package.kind,
        "invalid update paths"
    );
    Ok(package)
}

#[cfg(windows)]
fn install(package: &Package) -> Result<()> {
    use std::ffi::c_void;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::os::windows::process::CommandExt;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> isize;
        fn WaitForSingleObject(handle: isize, timeout: u32) -> u32;
        fn GetLastError() -> u32;
    }
    verify(package)?;
    let process = unsafe {
        OpenProcess(0x0010_0000 /* SYNCHRONIZE */, 0, package.parent)
    };
    if process != 0 {
        let handle = unsafe { OwnedHandle::from_raw_handle(process as *mut c_void) };
        ensure!(
            unsafe { WaitForSingleObject(handle.as_raw_handle() as isize, 30_000) } == 0,
            "MTUI did not close; the update was not installed"
        );
    } else {
        ensure!(
            unsafe { GetLastError() } == 87,
            "could not wait for MTUI to close"
        );
    }
    match package.kind {
        Kind::Installed => {
            let target = package
                .executable
                .parent()
                .context("missing install directory")?;
            let status = std::process::Command::new(&package.payload)
                .args([
                    "/VERYSILENT",
                    "/SUPPRESSMSGBOXES",
                    "/NORESTART",
                    "/NOCLOSEAPPLICATIONS",
                ])
                .arg(format!("/DIR={}", target.display()))
                .creation_flags(0x0800_0000)
                .status()?;
            ensure!(
                status.success(),
                "the installer failed; MTUI was not updated"
            );
        }
        Kind::Portable => replace_portable(&package.payload, &package.executable)?,
        Kind::Linux => anyhow::bail!("a Linux update cannot be installed on Windows"),
    }
    if package.restart {
        std::process::Command::new(&package.executable)
            .creation_flags(0x0800_0000)
            .spawn()
            .context("the update installed, but MTUI could not restart")?;
    }
    let _ = fs::remove_file(package.payload.with_file_name("pending-update.json"));
    let _ = fs::remove_file(&package.payload);
    Ok(())
}

#[cfg(target_os = "linux")]
pub fn run_helper() -> Result<()> {
    linux::run_helper()
}

#[cfg(target_os = "linux")]
pub fn restart_if_pending() -> Result<()> {
    linux::restart_if_pending()
}

#[cfg(target_os = "linux")]
pub fn cleanup_completed() {
    if let Err(error) = linux::cleanup_completed() {
        eprintln!("Could not clean up the completed MTUI update: {error:#}");
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
pub fn run_helper() -> Result<()> {
    bail!("the updater cannot run on this platform")
}

#[cfg(any(windows, test))]
fn replace_portable(payload: &Path, target: &Path) -> Result<()> {
    let directory = target.parent().context("missing portable directory")?;
    let staged = directory.join(format!(".mtui-update-{}.exe", nonce()));
    let backup = directory.join(format!(".mtui-previous-{}.exe", nonce()));
    // Stage on the target volume so rename remains atomic for portable copies
    // on another drive. A failure before the swap leaves the old app intact.
    let result = (|| -> Result<()> {
        let mut source = File::open(payload)?;
        let mut destination = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&staged)?;
        std::io::copy(&mut source, &mut destination)?;
        destination.sync_all()?;
        drop(destination);
        fs::rename(target, &backup)?;
        if let Err(error) = fs::rename(&staged, target) {
            fs::rename(&backup, target).context("could not restore the previous executable")?;
            return Err(error.into());
        }
        let _ = fs::remove_file(&backup);
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&staged);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn metadata(tag: &str, kind: Kind, bytes: &[u8]) -> serde_json::Value {
        let number = tag.trim_start_matches('v');
        let name = match kind {
            Kind::Installed => format!("MTUI-{number}-Setup-x64.exe"),
            Kind::Portable => format!("MTUI-{number}-windows-x64-portable.exe"),
            Kind::Linux => format!("MTUI-{number}-linux-x64.tar.gz"),
        };
        serde_json::json!({"tag_name": tag, "draft": false, "prerelease": false, "assets": [{"name": name, "state": "uploaded", "size": bytes.len(), "digest": format!("sha256:{:x}", Sha256::digest(bytes)), "browser_download_url": format!("{DOWNLOADS}{tag}/{name}")}]})
    }

    #[test]
    fn releases_compare_numerically_and_select_the_matching_windows_package() {
        for kind in [Kind::Installed, Kind::Portable] {
            let raw = serde_json::to_vec(&metadata("v0.10.0", kind, b"MZpayload")).unwrap();
            assert_eq!(
                select_release(&raw, "0.9.3", kind)
                    .unwrap()
                    .unwrap()
                    .version,
                "0.10.0"
            );
            assert!(select_release(&raw, "0.10.0", kind).unwrap().is_none());
            assert!(select_release(&raw, "1.0.0", kind).unwrap().is_none());
        }
        for text in [
            "0.10.0-beta",
            "0.10",
            "0.10.0.1",
            "0.010.0",
            "../0.10.0",
            "1.0.0+build",
        ] {
            assert!(version(text).is_none());
        }
    }

    #[test]
    fn linux_updates_select_the_archive_including_sign_in_not_the_debian_package() {
        let raw = metadata("v0.12.0", Kind::Linux, &[0x1f, 0x8b, 0]);
        let release = select_release(&serde_json::to_vec(&raw).unwrap(), "0.11.3", Kind::Linux)
            .unwrap().unwrap();
        assert_eq!(release.asset.name, "MTUI-0.12.0-linux-x64.tar.gz");
        assert!(select_release(&serde_json::to_vec(&raw).unwrap(), "0.11.3", Kind::Portable).is_err());
        assert_eq!(package_kind(Path::new("/home/user/.local/lib/mtui/mtui")) == Kind::Linux, cfg!(target_os = "linux"));
    }

    #[test]
    fn unstable_missing_or_untrusted_assets_cannot_be_installed() {
        let source = metadata("v0.10.0", Kind::Portable, b"MZpayload");
        for (field, value) in [
            (
                "browser_download_url",
                serde_json::json!("https://example.com/update.exe"),
            ),
            ("size", serde_json::json!(MAX_PACKAGE + 1)),
            ("digest", serde_json::Value::Null),
            ("digest", serde_json::json!("sha256:bad")),
            ("state", serde_json::json!("new")),
        ] {
            let mut raw = source.clone();
            raw["assets"][0][field] = value;
            assert!(
                select_release(&serde_json::to_vec(&raw).unwrap(), "0.9.3", Kind::Portable)
                    .is_err()
            );
        }
        let mut draft = source.clone();
        draft["draft"] = true.into();
        assert!(
            select_release(
                &serde_json::to_vec(&draft).unwrap(),
                "0.9.3",
                Kind::Portable
            )
            .is_err()
        );
        let mut preview = source;
        preview["prerelease"] = true.into();
        assert!(
            select_release(
                &serde_json::to_vec(&preview).unwrap(),
                "0.9.3",
                Kind::Portable
            )
            .is_err()
        );
    }

    #[test]
    fn portable_replacement_preserves_the_old_file_when_staging_fails_and_verifies_bytes() {
        let directory = std::env::temp_dir().join(format!("mtui-update-test-{}", nonce()));
        fs::create_dir(&directory).unwrap();
        let target = directory.join("mtui.exe");
        let payload = directory.join("new.exe");
        fs::write(&target, b"previous").unwrap();
        assert!(replace_portable(&payload, &target).is_err());
        assert_eq!(fs::read(&target).unwrap(), b"previous");
        fs::write(&payload, b"MZpayload").unwrap();
        let package = Package {
            executable: target.clone(),
            payload: payload.clone(),
            digest: format!("sha256:{:x}", Sha256::digest(b"MZpayload")),
            size: 9,
            kind: Kind::Portable,
            parent: 0,
            restart: true,
        };
        verify(&package).unwrap();
        fs::write(&payload, b"MZchanged").unwrap();
        assert!(verify(&package).is_err());
        fs::write(&payload, b"MZpayload").unwrap();
        replace_portable(&payload, &target).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"MZpayload");
        fs::remove_file(target).unwrap();
        fs::remove_file(payload).unwrap();
        fs::remove_dir(directory).unwrap();
    }

    #[test]
    fn download_verifies_complete_bytes_and_discards_corrupt_or_truncated_packages() {
        use crate::source::http::test_http::{immediate, serve};
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let http = reqwest::Client::new();
        for bytes in [
            b"MZpayload".as_slice(),
            b"MZcorrupt".as_slice(),
            b"MZ".as_slice(),
        ] {
            let reply = [
                b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\nConnection: close\r\n\r\n".as_slice(),
                bytes,
            ]
            .concat();
            let (url, server) = serve(vec![immediate(&reply)]);
            let raw =
                serde_json::to_vec(&metadata("v0.10.0", Kind::Portable, b"MZpayload")).unwrap();
            let mut release = select_release(&raw, "0.9.3", Kind::Portable)
                .unwrap()
                .unwrap();
            release.asset.browser_download_url = url;
            let (sender, receiver) = mpsc::channel();
            let result = runtime.block_on(download(
                &http,
                release,
                PathBuf::from("unused.exe"),
                Kind::Portable,
                &sender,
            ));
            assert_eq!(result.is_ok(), bytes == b"MZpayload");
            if let Ok(package) = result {
                verify(&package).unwrap();
                assert!(
                    receiver
                        .try_iter()
                        .any(|event| matches!(event, Event::Progress(100)))
                );
                let directory = package.payload.parent().unwrap().to_path_buf();
                fs::remove_file(package.payload).unwrap();
                fs::remove_dir(directory).unwrap();
            }
            assert_eq!(server.join().unwrap().len(), 1);
        }
    }

    fn unused_package() -> Package {
        Package {
            executable: "unused.exe".into(),
            payload: "unused-new.exe".into(),
            digest: "unused".into(),
            size: 0,
            kind: Kind::Portable,
            parent: 0,
            restart: true,
        }
    }

    /// An automatic update that has just finished downloading.
    fn downloaded_automatically() -> State {
        let (sender, receiver) = mpsc::channel();
        let mut state = State {
            status: Status::Downloading { version: "9.9.9".into(), percent: 100 },
            receiver: Some(receiver),
            due: Some(Instant::now() + CHECK_INTERVAL),
            automatic: true,
            chosen: None,
        };
        sender.send(Event::Downloaded(Ok(unused_package()))).unwrap();
        assert!(state.poll().is_none(), "an automatic update must not restart MTUI");
        assert!(state.ready());
        state
    }

    #[test]
    fn an_automatic_update_waits_for_mtui_to_close() {
        if crate::app::testing::scenarios::isolated_config("an_automatic_update_waits_for_mtui_to_close").is_none() { return; }
        let mut state = downloaded_automatically();
        state.tick(Instant::now() + CHECK_INTERVAL * 2);
        assert!(state.ready(), "a waiting update is not checked again");
        let package = state.take_ready().unwrap();
        assert!(!package.restart, "closing MTUI must not open it again");
        assert!(state.take_ready().is_none());

        // The next start knows it did not become 9.9.9, and waits a day to retry.
        assert!(checked_recently(&marker().unwrap()));
        assert!(!just_updated());
        assert!(checked_recently(&marker().unwrap()));
        record(env!("CARGO_PKG_VERSION"));
        assert!(just_updated());
        assert!(!just_updated(), "announced once");
    }

    #[test]
    fn a_waiting_update_can_be_installed_now_or_turned_off() {
        let mut state = downloaded_automatically();
        state.activate();
        assert!(state.poll().unwrap().restart);
        assert!(state.take_ready().is_none());

        let mut state = downloaded_automatically();
        state.set_automatic(false);
        assert!(state.take_ready().is_none());
    }

    #[test]
    fn automatic_failures_stay_quiet_and_retry_later() {
        for event in [Event::Checked(Err("offline".into())), Event::Downloaded(Err("offline".into()))] {
            let (sender, receiver) = mpsc::channel();
            let mut state = State {
                status: Status::Checking,
                receiver: Some(receiver),
                due: Some(Instant::now()),
                automatic: true,
                chosen: None,
            };
            sender.send(event).unwrap();
            assert!(state.poll().is_none());
            assert!(!state.failed());
            assert!(state.due.unwrap() > Instant::now() + CHECK_INTERVAL / 8);
        }
        let mut state = State::default();
        state.tick(Instant::now());
        assert!(matches!(state.status, Status::Idle), "off means no requests");
    }

    #[test]
    fn copies_built_from_source_are_never_replaced_automatically() {
        let root = tempfile::tempdir().unwrap();
        let target = root.path().join("target");
        fs::create_dir(&target).unwrap();
        fs::write(target.join("CACHEDIR.TAG"), "").unwrap();
        assert!(is_build_output(&target.join("release").join("mtui.exe")));
        assert!(is_build_output(&target.join("x86_64-pc-windows-msvc").join("release").join("mtui.exe")));
        assert!(!is_build_output(&root.path().join("MTUI").join("mtui.exe")));
    }

    #[test]
    fn only_old_update_folders_are_removed() {
        let root = tempfile::tempdir().unwrap();
        for name in ["0.12.0-10-20", "0.12.0-10", "notes", "backup-10-20"] {
            fs::create_dir(root.path().join(name)).unwrap();
            fs::write(root.path().join(name).join("file"), b"x").unwrap();
        }
        remove_old_folders(root.path(), CHECK_INTERVAL);
        assert!(root.path().join("0.12.0-10-20").exists());
        remove_old_folders(root.path(), Duration::ZERO);
        let mut left: Vec<_> = fs::read_dir(root.path()).unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect();
        left.sort();
        assert_eq!(left, ["0.12.0-10", "backup-10-20", "notes"]);
    }

    #[test]
    fn updater_reports_progress_errors_and_completion_without_duplicate_workers() {
        let (sender, receiver) = mpsc::channel();
        let mut state = State {
            status: Status::Checking,
            receiver: Some(receiver),
            ..State::default()
        };
        state.activate();
        sender.send(Event::Checked(Ok(None))).unwrap();
        state.poll();
        assert!(matches!(state.status, Status::Current));
        state.status = Status::Downloading {
            version: "0.10.0".into(),
            percent: 0,
        };
        state.activate();
        sender.send(Event::Progress(65)).unwrap();
        state.poll();
        assert_eq!(state.label(), "Downloading 65%");
        sender
            .send(Event::Downloaded(Err("offline".into())))
            .unwrap();
        state.poll();
        assert!(state.failed());
        assert_eq!(state.detail(), "offline");
        let (sender, receiver) = mpsc::channel();
        state.receiver = Some(receiver);
        state.status = Status::Downloading {
            version: "0.10.0".into(),
            percent: 100,
        };
        sender
            .send(Event::Downloaded(Ok(unused_package())))
            .unwrap();
        assert!(state.poll().is_some());
        assert!(matches!(state.status, Status::Installing));
        assert!(state.poll().is_none());
    }

    #[test]
    #[ignore = "downloads and verifies stable GitHub release packages; no installation"]
    fn latest_published_windows_release_has_both_verified_update_packages() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let http = client().unwrap();
        for kind in [Kind::Installed, Kind::Portable] {
            let release = runtime
                .block_on(latest(&http, "0.0.0", kind))
                .unwrap()
                .unwrap();
            println!(
                "{}: {} ({} bytes, SHA-256 provided)",
                release.version, release.asset.name, release.asset.size
            );
            let (sender, _) = mpsc::channel();
            let package = runtime
                .block_on(download(
                    &http,
                    release,
                    std::env::current_exe().unwrap(),
                    kind,
                    &sender,
                ))
                .unwrap();
            verify(&package).unwrap();
            let directory = package.payload.parent().unwrap().to_path_buf();
            fs::remove_file(package.payload).unwrap();
            fs::remove_dir(directory).unwrap();
        }
    }
}
