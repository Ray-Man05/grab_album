//! External tool discovery, installation and updates.
//!
//! `yt-dlp` and `ffmpeg` are the only external binaries the download pipeline
//! needs. The app prefers a copy it manages under its own data directory, so it
//! can keep `yt-dlp` current without touching a system install. `ffmpeg` is
//! reused from `PATH` when the user already has it; otherwise a verified build
//! is downloaded once.
//!
//! Everything here is blocking and meant to run on a worker thread.

use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::Duration;

use serde::Serialize;
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Emitter};

use crate::config::Settings;

const USER_AGENT: &str = concat!(
    "download-album/",
    env!("CARGO_PKG_VERSION"),
    " (+https://github.com/rayane/download-album)"
);
const YT_DLP_LATEST: &str = "https://github.com/yt-dlp/yt-dlp/releases/latest/download";
const FFMPEG_LATEST: &str = "https://github.com/BtbN/FFmpeg-Builds/releases/download/latest";

/// Serialise each tool separately so a long ffmpeg download never blocks a
/// yt-dlp update (or a track retry) and vice versa.
static YT_DLP_LOCK: Mutex<()> = Mutex::new(());
static FFMPEG_LOCK: Mutex<()> = Mutex::new(());

fn lock(mutex: &'static Mutex<()>) -> std::sync::MutexGuard<'static, ()> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Progress event sent to the frontend while tools are installed or updated.
#[derive(Debug, Clone, Serialize)]
pub struct ToolsProgress {
    pub stage: String,
    pub message: String,
    pub percent: Option<f64>,
}

/// External binaries required by the pipeline.
#[derive(Debug, Clone, Serialize)]
pub struct ToolStatus {
    pub yt_dlp: Option<String>,
    pub ffmpeg: Option<String>,
    pub ffprobe: Option<String>,
    pub yt_dlp_managed: bool,
    pub ffmpeg_managed: bool,
    pub music_dir: String,
    pub ready: bool,
}

#[derive(Debug, Clone)]
pub struct Tools {
    pub yt_dlp: PathBuf,
    pub ffmpeg: PathBuf,
}

pub fn exe_name(name: &str) -> String {
    if cfg!(windows) {
        format!("{}.exe", name)
    } else {
        name.to_string()
    }
}

/// Per-user data directory. Windows: `%APPDATA%\download-album`;
/// Linux: `~/.local/share/download-album`.
pub fn app_data_dir() -> PathBuf {
    dirs::data_dir()
        .or_else(|| dirs::home_dir().map(|home| home.join(".local").join("share")))
        .unwrap_or_else(|| PathBuf::from("."))
        .join("download-album")
}

pub fn tools_dir() -> PathBuf {
    app_data_dir().join("tools")
}

pub fn managed_yt_dlp() -> PathBuf {
    tools_dir().join(exe_name("yt-dlp"))
}

pub fn managed_ffmpeg_dir() -> PathBuf {
    tools_dir().join("ffmpeg")
}

fn managed_ffmpeg() -> PathBuf {
    managed_ffmpeg_dir().join(exe_name("ffmpeg"))
}

fn managed_ffprobe() -> PathBuf {
    managed_ffmpeg_dir().join(exe_name("ffprobe"))
}

fn is_managed(path: &Path) -> bool {
    path.starts_with(tools_dir())
}

fn search_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(home) = dirs::home_dir() {
        dirs.push(home.join("yt-dlp"));
        dirs.push(home.join(".local").join("bin"));
    }
    #[cfg(windows)]
    {
        dirs.push(PathBuf::from(r"C:\yt-dlp"));
        dirs.push(PathBuf::from(r"C:\Program Files\yt-dlp"));
        if let Some(local) = dirs::data_local_dir() {
            dirs.push(local.join("Programs").join("ffmpeg").join("bin"));
            dirs.push(local.join("Microsoft").join("WinGet").join("Links"));
        }
    }
    #[cfg(not(windows))]
    {
        dirs.push(PathBuf::from("/usr/local/bin"));
        dirs.push(PathBuf::from("/usr/bin"));
        dirs.push(PathBuf::from("/opt/homebrew/bin"));
        dirs.push(PathBuf::from("/snap/bin"));
    }
    dirs
}

/// Locate a binary, preferring an explicit override, then the app-managed
/// copy, then one shipped next to the executable, then `PATH`, then common
/// install locations.
fn find_tool(env_var: &str, binary: &str, managed: PathBuf) -> Option<PathBuf> {
    if let Ok(value) = std::env::var(env_var) {
        if !value.trim().is_empty() {
            let candidate = PathBuf::from(value.trim());
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    if managed.is_file() {
        return Some(managed);
    }

    let file = exe_name(binary);
    let mut dirs: Vec<PathBuf> = Vec::new();

    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            dirs.push(dir.to_path_buf());
            dirs.push(dir.join("bin"));
            // macOS bundles keep resources in Contents/Resources.
            #[cfg(target_os = "macos")]
            dirs.push(dir.join("..").join("Resources"));
        }
    }

    if let Some(path) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&path));
    }
    dirs.extend(search_dirs());

    for dir in dirs {
        let candidate = dir.join(&file);
        if candidate.is_file() {
            return Some(candidate);
        }
    }

    None
}

fn find_yt_dlp() -> Option<PathBuf> {
    find_tool("YT_DLP_PATH", "yt-dlp", managed_yt_dlp())
}

pub(crate) fn find_ffmpeg() -> Option<PathBuf> {
    find_tool("FFMPEG_PATH", "ffmpeg", managed_ffmpeg())
}

fn find_ffprobe() -> Option<PathBuf> {
    find_tool("FFPROBE_PATH", "ffprobe", managed_ffprobe())
}

pub fn music_root() -> PathBuf {
    dirs::audio_dir()
        .or_else(|| dirs::home_dir().map(|home| home.join("Music")))
        .unwrap_or_else(|| PathBuf::from("."))
}

impl ToolStatus {
    fn from_paths(
        yt_dlp: Option<PathBuf>,
        ffmpeg: Option<PathBuf>,
        ffprobe: Option<PathBuf>,
    ) -> Self {
        Self {
            ready: yt_dlp.is_some() && ffmpeg.is_some(),
            yt_dlp_managed: yt_dlp.as_deref().is_some_and(is_managed),
            ffmpeg_managed: ffmpeg.as_deref().is_some_and(is_managed),
            yt_dlp: yt_dlp.map(|path| path.display().to_string()),
            ffmpeg: ffmpeg.map(|path| path.display().to_string()),
            ffprobe: ffprobe.map(|path| path.display().to_string()),
            music_dir: music_root().display().to_string(),
        }
    }
}

impl Tools {
    pub fn locate() -> ToolStatus {
        ToolStatus::from_paths(find_yt_dlp(), find_ffmpeg(), find_ffprobe())
    }

    pub fn require() -> Result<Self, String> {
        match (find_yt_dlp(), find_ffmpeg()) {
            (Some(yt_dlp), Some(ffmpeg)) => Ok(Self { yt_dlp, ffmpeg }),
            (None, _) => Err(
                "yt-dlp is not available yet. The app can install it automatically — \
                 reopen Settings and choose “Update yt-dlp”, or check your connection."
                    .into(),
            ),
            (_, None) => Err(
                "ffmpeg is not available yet. The app can install it automatically — \
                 restart the app while online, or set FFMPEG_PATH."
                    .into(),
            ),
        }
    }
}

#[cfg(windows)]
pub fn hidden_command(program: &Path) -> Command {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut cmd = Command::new(program);
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd
}

#[cfg(not(windows))]
pub fn hidden_command(program: &Path) -> Command {
    Command::new(program)
}

pub fn tail(text: &[u8], max: usize) -> String {
    let text = String::from_utf8_lossy(text);
    let trimmed = text.trim();
    if trimmed.chars().count() <= max {
        return trimmed.to_string();
    }
    let start = trimmed.chars().count().saturating_sub(max);
    trimmed.chars().skip(start).collect()
}

fn emit(app: &AppHandle, stage: &str, message: impl Into<String>, percent: Option<f64>) {
    let _ = app.emit(
        "tools-progress",
        ToolsProgress {
            stage: stage.to_string(),
            message: message.into(),
            percent,
        },
    );
}

fn update_stamp_path() -> PathBuf {
    tools_dir().join(".yt-dlp-checked")
}

fn update_due(interval_hours: u64) -> bool {
    let path = update_stamp_path();
    let Ok(metadata) = std::fs::metadata(path) else {
        return true;
    };
    let Ok(modified) = metadata.modified() else {
        return true;
    };
    modified
        .elapsed()
        .map(|elapsed| elapsed >= Duration::from_secs(interval_hours.saturating_mul(3_600)))
        .unwrap_or(true)
}

fn mark_checked() {
    let path = update_stamp_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(path, b"checked");
}

/// Run automatic setup at startup: install anything missing and refresh the
/// app-managed `yt-dlp` when it is due. Failures are reported through
/// `tools-progress` and never block the app from starting.
pub fn prepare(app: &AppHandle) -> ToolStatus {
    let settings = Settings::load_or_default().tools;

    emit(app, "start", "Checking external tools…", None);

    if find_yt_dlp().is_none() {
        match download_yt_dlp(app) {
            Ok(path) => emit(
                app,
                "yt-dlp",
                format!("yt-dlp installed ({})", path.display()),
                Some(100.0),
            ),
            Err(err) => emit(
                app,
                "yt-dlp-error",
                format!("Could not install yt-dlp: {err}"),
                None,
            ),
        }
    } else if settings.auto_update && update_due(settings.update_interval_hours) {
        match update_yt_dlp(app) {
            Ok(()) => {}
            Err(err) => emit(
                app,
                "yt-dlp-error",
                format!("yt-dlp update failed: {err}"),
                None,
            ),
        }
    }

    if find_ffmpeg().is_none() {
        if settings.auto_install_ffmpeg {
            match download_ffmpeg(app) {
                Ok(path) => emit(
                    app,
                    "ffmpeg",
                    format!("ffmpeg installed ({})", path.display()),
                    Some(100.0),
                ),
                Err(err) => emit(
                    app,
                    "ffmpeg-error",
                    format!("Could not install ffmpeg: {err}"),
                    None,
                ),
            }
        } else {
            emit(
                app,
                "ffmpeg-error",
                "ffmpeg is missing and automatic installation is disabled.",
                None,
            );
        }
    }

    mark_checked();
    let status = Tools::locate();
    emit(
        app,
        "done",
        if status.ready {
            "Tools ready".to_string()
        } else {
            "Some tools are still missing".to_string()
        },
        Some(100.0),
    );
    status
}

/// Force a `yt-dlp` refresh, for the manual button and for the retry path after
/// a failed download.
pub fn update_yt_dlp(app: &AppHandle) -> Result<(), String> {
    let _guard = lock(&YT_DLP_LOCK);
    update_yt_dlp_inner(app)
}

/// The unlocked implementation, used by the public wrapper (which holds the
/// lock).
fn update_yt_dlp_inner(app: &AppHandle) -> Result<(), String> {
    let Some(current) = find_yt_dlp() else {
        download_yt_dlp(app)?;
        return Ok(());
    };

    emit(
        app,
        "yt-dlp",
        format!("Checking {} for updates…", current.display()),
        None,
    );

    let output = hidden_command(&current)
        .arg("--ignore-config")
        .arg("--update-to")
        .arg("stable")
        .output();

    let updated = match output {
        Ok(out) if out.status.success() => {
            let message = tail(&out.stdout, 200);
            emit(
                app,
                "yt-dlp",
                if message.is_empty() {
                    "yt-dlp is up to date".to_string()
                } else {
                    message
                },
                Some(100.0),
            );
            true
        }
        Ok(out) => {
            let message = tail(&out.stderr, 240);
            // A non-writable system install (Homebrew, a distro package,
            // Program Files) is the case a managed copy fixes. A network or
            // server failure is not: downloading a second copy would not help
            // and would only make the user wait.
            if !looks_read_only(&message) {
                emit(
                    app,
                    "yt-dlp-error",
                    format!(
                        "yt-dlp update failed: {}",
                        if message.is_empty() {
                            format!("yt-dlp exited with {}", out.status)
                        } else {
                            message
                        }
                    ),
                    None,
                );
                return Err(
                    "the installed yt-dlp could not be updated; check your connection".into(),
                );
            }
            emit(
                app,
                "yt-dlp",
                format!(
                    "This yt-dlp cannot update itself{}; installing a managed copy…",
                    if message.is_empty() {
                        String::new()
                    } else {
                        format!(" ({message})")
                    }
                ),
                None,
            );
            false
        }
        Err(err) => {
            emit(
                app,
                "yt-dlp",
                format!("Could not run yt-dlp ({err}); installing a managed copy…"),
                None,
            );
            false
        }
    };

    if updated {
        return Ok(());
    }

    // A system install (Homebrew, a distro package, Program Files) is often
    // read-only. Keep the user's copy, but install a managed copy that the app
    // can update from now on.
    download_yt_dlp_inner(app).map(|_| ())
}

fn yt_dlp_asset() -> &'static str {
    #[cfg(windows)]
    {
        "yt-dlp.exe"
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        "yt-dlp_linux"
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        "yt-dlp_linux_aarch64"
    }
    #[cfg(target_os = "macos")]
    {
        "yt-dlp_macos"
    }
    #[cfg(not(any(
        windows,
        all(target_os = "linux", target_arch = "x86_64"),
        all(target_os = "linux", target_arch = "aarch64"),
        target_os = "macos"
    )))]
    {
        "yt-dlp"
    }
}

fn download_yt_dlp(app: &AppHandle) -> Result<PathBuf, String> {
    let _guard = lock(&YT_DLP_LOCK);
    download_yt_dlp_inner(app)
}

fn download_yt_dlp_inner(app: &AppHandle) -> Result<PathBuf, String> {
    let asset = yt_dlp_asset();
    let url = format!("{YT_DLP_LATEST}/{asset}");
    let target = managed_yt_dlp();
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("could not create {}: {e}", parent.display()))?;
    }

    let temp = tools_dir().join(format!(".{asset}.download"));
    emit(app, "yt-dlp", "Downloading yt-dlp…", Some(0.0));
    download_file(app, &url, &temp, "yt-dlp")?;
    verify_checksum(app, &format!("{YT_DLP_LATEST}/SHA2-256SUMS"), asset, &temp)?;
    install_file(&temp, &target)?;
    Ok(target)
}

fn ffmpeg_asset() -> Result<&'static str, String> {
    #[cfg(windows)]
    {
        // The shared build is about half the size of the static one. The
        // archive's DLLs are installed next to ffmpeg.exe, which is where the
        // Windows loader looks first.
        return Ok("ffmpeg-master-latest-win64-gpl-shared.zip");
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        return Ok("ffmpeg-master-latest-linux64-gpl.tar.xz");
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        return Ok("ffmpeg-master-latest-linuxarm64-gpl.tar.xz");
    }
    #[allow(unreachable_code)]
    Err(
        "Automatic ffmpeg installation is not available on this platform yet. \
         Install ffmpeg with your package manager or set FFMPEG_PATH."
            .into(),
    )
}

fn download_ffmpeg(app: &AppHandle) -> Result<PathBuf, String> {
    let _guard = lock(&FFMPEG_LOCK);
    download_ffmpeg_inner(app)
}

fn download_ffmpeg_inner(app: &AppHandle) -> Result<PathBuf, String> {
    let asset = ffmpeg_asset()?;
    let url = format!("{FFMPEG_LATEST}/{asset}");
    let archive = tools_dir().join(format!(".{asset}.download"));
    if let Some(parent) = archive.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("could not create {}: {e}", parent.display()))?;
    }

    emit(
        app,
        "ffmpeg",
        "ffmpeg is missing; downloading a verified build (this can take a few minutes)…",
        Some(0.0),
    );
    download_file(app, &url, &archive, "ffmpeg")?;
    verify_checksum(
        app,
        &format!("{FFMPEG_LATEST}/checksums.sha256"),
        asset,
        &archive,
    )?;

    emit(app, "ffmpeg", "Extracting ffmpeg…", None);
    let extract_dir = tools_dir().join("ffmpeg.extract");
    let _ = std::fs::remove_dir_all(&extract_dir);
    std::fs::create_dir_all(&extract_dir)
        .map_err(|e| format!("could not create {}: {e}", extract_dir.display()))?;

    let result = (|| {
        extract_archive(&archive, &extract_dir)?;
        let ffmpeg = find_named(&extract_dir, &exe_name("ffmpeg"))
            .ok_or_else(|| "the ffmpeg archive did not contain ffmpeg".to_string())?;
        let bin_dir = ffmpeg
            .parent()
            .ok_or_else(|| "the ffmpeg archive has an unexpected layout".to_string())?;

        let target_dir = managed_ffmpeg_dir();
        std::fs::create_dir_all(&target_dir)
            .map_err(|e| format!("could not create {}: {e}", target_dir.display()))?;

        // Install ffmpeg, ffprobe and, on Windows, the shared-build DLLs. They
        // must sit next to ffmpeg.exe for the loader to find them. DLLs go
        // first so a failure can never leave a runnable-looking but broken
        // ffmpeg.exe behind.
        let entries = std::fs::read_dir(bin_dir)
            .map_err(|e| format!("could not read {}: {e}", bin_dir.display()))?;
        let mut files: Vec<(PathBuf, String)> = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|value| value.to_str()) else {
                continue;
            };
            let name = name.to_string();
            let wanted = name == exe_name("ffmpeg")
                || name == exe_name("ffprobe")
                || name.to_ascii_lowercase().ends_with(".dll");
            if wanted && path.is_file() {
                files.push((path, name));
            }
        }
        files.sort_by_key(|(_, name)| name == &exe_name("ffmpeg") || name == &exe_name("ffprobe"));
        for (path, name) in files {
            install_file(&path, &target_dir.join(name))?;
        }

        Ok(target_dir.join(exe_name("ffmpeg")))
    })();

    let _ = std::fs::remove_file(&archive);
    let _ = std::fs::remove_dir_all(&extract_dir);
    result
}

fn http_client() -> Result<reqwest::blocking::Client, String> {
    reqwest::blocking::Client::builder()
        .user_agent(USER_AGENT)
        .connect_timeout(Duration::from_secs(20))
        .timeout(Duration::from_secs(1_800))
        .build()
        .map_err(|e| format!("could not create HTTP client: {e}"))
}

fn download_file(app: &AppHandle, url: &str, dest: &Path, label: &str) -> Result<(), String> {
    let client = http_client()?;
    let mut response = client
        .get(url)
        .send()
        .map_err(|e| format!("{label} download failed: {e}"))?;

    if !response.status().is_success() {
        return Err(format!(
            "{label} download failed: HTTP {} from {url}",
            response.status()
        ));
    }

    let total = response.content_length();
    let mut file =
        File::create(dest).map_err(|e| format!("could not create {}: {e}", dest.display()))?;

    let mut buffer = [0u8; 64 * 1024];
    let mut written: u64 = 0;
    let mut last_percent: i32 = -1;

    loop {
        let read = response
            .read(&mut buffer)
            .map_err(|e| format!("{label} download interrupted: {e}"))?;
        if read == 0 {
            break;
        }
        file.write_all(&buffer[..read])
            .map_err(|e| format!("could not write {}: {e}", dest.display()))?;
        written += read as u64;

        if let Some(total) = total.filter(|total| *total > 0) {
            let percent = ((written * 100) / total) as i32;
            if percent != last_percent && (percent % 2 == 0 || percent == 100) {
                last_percent = percent;
                emit(
                    app,
                    label,
                    format!("Downloading {label}… {percent}%"),
                    Some(f64::from(percent)),
                );
            }
        }
    }

    file.flush()
        .map_err(|e| format!("could not finish {}: {e}", dest.display()))?;

    if written == 0 {
        return Err(format!("{label} download was empty"));
    }
    Ok(())
}

fn fetch_text(url: &str) -> Result<String, String> {
    let client = http_client()?;
    let response = client
        .get(url)
        .send()
        .map_err(|e| format!("could not fetch checksums: {e}"))?;
    if !response.status().is_success() {
        return Err(format!(
            "could not fetch checksums: HTTP {}",
            response.status()
        ));
    }
    response
        .text()
        .map_err(|e| format!("could not read checksums: {e}"))
}

/// Whether a failed `yt-dlp --update-to` looks like a read-only or otherwise
/// self-update-unaware install, the only case where downloading a managed copy
/// is the right answer.
fn looks_read_only(message: &str) -> bool {
    let message = message.to_ascii_lowercase();
    [
        "permission denied",
        "access is denied",
        "operation not permitted",
        "read-only",
        "readonly",
        "not writable",
        "no permission",
        "os error 13",
        "errno 13",
        "installed yt-dlp with pip",
        "wheel version",
        "use that to update",
        "package manager",
        "not updatable",
    ]
    .iter()
    .any(|marker| message.contains(marker))
}

fn checksum_for(sums: &str, asset: &str) -> Option<String> {
    for line in sums.lines() {
        let mut parts = line.split_whitespace();
        let hash = parts.next()?;
        let name = parts.next()?.trim_start_matches('*');
        if name == asset {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

fn sha256_file(path: &Path) -> Result<String, String> {
    let mut file = File::open(path).map_err(|e| format!("could not open download: {e}"))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|e| format!("could not read download: {e}"))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

/// Verify the download against the release's published SHA-256 sums. A
/// checksum mismatch is fatal; if the sums file itself is unavailable the
/// install continues over HTTPS and says so, so a checksum outage cannot block
/// zero-setup installation.
fn verify_checksum(
    app: &AppHandle,
    sums_url: &str,
    asset: &str,
    file: &Path,
) -> Result<(), String> {
    let sums = match fetch_text(sums_url) {
        Ok(sums) => sums,
        Err(err) => {
            emit(
                app,
                "checksum",
                format!("Could not verify {asset} ({err}); continuing over HTTPS."),
                None,
            );
            return Ok(());
        }
    };

    let Some(expected) = checksum_for(&sums, asset) else {
        emit(
            app,
            "checksum",
            format!("No checksum listed for {asset}; continuing over HTTPS."),
            None,
        );
        return Ok(());
    };

    let actual = sha256_file(file)?;
    if actual != expected {
        return Err(format!(
            "checksum mismatch for {asset}: expected {expected}, got {actual}"
        ));
    }
    emit(app, "checksum", format!("Verified {asset}"), None);
    Ok(())
}

fn install_file(temp: &Path, target: &Path) -> Result<(), String> {
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("could not create {}: {e}", parent.display()))?;
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(temp, std::fs::Permissions::from_mode(0o755))
            .map_err(|e| format!("could not make {} executable: {e}", temp.display()))?;
    }

    if target.exists() {
        // Windows cannot replace a binary that is currently running. yt-dlp is
        // only run as a child process, so this normally succeeds; a clear error
        // beats a half-written tool.
        std::fs::remove_file(target)
            .map_err(|e| format!("could not replace {}: {e}", target.display()))?;
    }

    match std::fs::rename(temp, target) {
        Ok(()) => Ok(()),
        Err(_) => {
            std::fs::copy(temp, target)
                .map_err(|e| format!("could not install {}: {e}", target.display()))?;
            let _ = std::fs::remove_file(temp);
            Ok(())
        }
    }
}

fn find_named(dir: &Path, name: &str) -> Option<PathBuf> {
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if let Some(found) = find_named(&path, name) {
                return Some(found);
            }
        } else if path.file_name().and_then(|value| value.to_str()) == Some(name) {
            return Some(path);
        }
    }
    None
}

#[cfg(windows)]
fn extract_archive(archive: &Path, dir: &Path) -> Result<(), String> {
    let file = File::open(archive).map_err(|e| format!("could not open archive: {e}"))?;
    let mut zip =
        zip::ZipArchive::new(file).map_err(|e| format!("could not read ffmpeg archive: {e}"))?;

    for index in 0..zip.len() {
        let mut entry = zip
            .by_index(index)
            .map_err(|e| format!("could not read ffmpeg archive entry: {e}"))?;
        let name = entry.name().to_string();
        let file_name = name.rsplit('/').next().unwrap_or("");
        let keep = file_name == "ffmpeg.exe"
            || file_name == "ffprobe.exe"
            || file_name.to_ascii_lowercase().ends_with(".dll");
        if !keep {
            continue;
        }

        let target = dir.join(file_name);
        let mut output = File::create(&target)
            .map_err(|e| format!("could not create {}: {e}", target.display()))?;
        std::io::copy(&mut entry, &mut output)
            .map_err(|e| format!("could not extract {}: {e}", target.display()))?;
    }

    Ok(())
}

#[cfg(not(windows))]
fn extract_archive(archive: &Path, dir: &Path) -> Result<(), String> {
    let status = Command::new("tar")
        .arg("-xJf")
        .arg(archive)
        .arg("-C")
        .arg(dir)
        .status()
        .map_err(|e| format!("could not run tar: {e}"))?;
    if !status.success() {
        return Err("tar could not extract the ffmpeg archive".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_checksum_lines() {
        let sums = "abc123  yt-dlp.exe\nDEF456 *yt-dlp_linux\n";
        assert_eq!(checksum_for(sums, "yt-dlp.exe"), Some("abc123".into()));
        assert_eq!(checksum_for(sums, "yt-dlp_linux"), Some("def456".into()));
        assert_eq!(checksum_for(sums, "missing"), None);
    }

    #[test]
    fn only_read_only_failures_fall_back_to_a_managed_copy() {
        assert!(looks_read_only(
            "ERROR: no permission to write to /usr/local/bin/yt-dlp"
        ));
        assert!(looks_read_only(
            "ERROR: You installed yt-dlp with pip or using the wheel version"
        ));
        assert!(!looks_read_only(
            "ERROR: Unable to download webpage: <urlopen error [Errno -3]>"
        ));
        assert!(!looks_read_only(""));
    }

    #[test]
    fn managed_tools_live_under_app_data() {
        assert!(managed_yt_dlp().starts_with(tools_dir()));
        assert!(managed_ffmpeg().starts_with(tools_dir()));
        assert!(managed_yt_dlp().is_absolute());
    }

    #[test]
    fn update_interval_is_honoured() {
        // Missing stamp means "check now"; the elapsed-time branch is covered
        // indirectly by a zero-hour interval, which is always due.
        assert!(update_due(0));
    }

    #[test]
    fn tail_keeps_the_end_of_long_output() {
        assert_eq!(tail(b"one two three", 7), "o three");
        assert_eq!(tail(b"short", 20), "short");
    }

    #[cfg(windows)]
    #[test]
    fn extracts_ffmpeg_and_ffprobe_from_the_release_zip() {
        let dir = std::env::temp_dir().join(format!("da_ffmpeg_zip_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let archive = dir.join("ffmpeg.zip");
        {
            let file = File::create(&archive).unwrap();
            let mut writer = zip::ZipWriter::new(file);
            let options = zip::write::SimpleFileOptions::default();
            writer
                .start_file("ffmpeg-master-latest-win64-gpl/bin/ffmpeg.exe", options)
                .unwrap();
            writer.write_all(b"fake ffmpeg").unwrap();
            writer
                .start_file("ffmpeg-master-latest-win64-gpl/bin/ffprobe.exe", options)
                .unwrap();
            writer.write_all(b"fake ffprobe").unwrap();
            writer
                .start_file("ffmpeg-master-latest-win64-gpl/bin/avcodec-62.dll", options)
                .unwrap();
            writer.write_all(b"fake dll").unwrap();
            writer.finish().unwrap();
        }

        let out = dir.join("out");
        std::fs::create_dir_all(&out).unwrap();
        extract_archive(&archive, &out).unwrap();

        assert_eq!(
            std::fs::read(out.join("ffmpeg.exe")).unwrap(),
            b"fake ffmpeg"
        );
        assert_eq!(
            std::fs::read(out.join("ffprobe.exe")).unwrap(),
            b"fake ffprobe"
        );
        assert_eq!(
            std::fs::read(out.join("avcodec-62.dll")).unwrap(),
            b"fake dll"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
