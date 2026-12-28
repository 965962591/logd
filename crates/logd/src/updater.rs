//! Check and stage updates from GitHub Releases. Installation is a separate user action.

use kaishin::{detect_install_method, InstallMethod};
use serde::Deserialize;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const GITHUB_OWNER: &str = "965962591";
const GITHUB_REPOSITORY: &str = "logd";
const USER_AGENT: &str = concat!("logd/", env!("CARGO_PKG_VERSION"));

#[derive(Clone, Debug)]
pub struct ManualRelease {
    pub version: String,
    download_url: String,
    pub size: u64,
}

#[derive(Debug)]
pub enum UpdateEvent {
    Available(ManualRelease),
    UpToDate,
    Progress { downloaded: u64, total: u64 },
    Ready(StagedUpdate),
    Error(String),
}

#[derive(Debug)]
pub(crate) enum UpdateStatus {
    Idle,
    Checking,
    Available(ManualRelease),
    Downloading {
        release: ManualRelease,
        downloaded: u64,
        total: u64,
    },
    DownloadFailed {
        release: ManualRelease,
        error: String,
    },
    Ready {
        staged: StagedUpdate,
        error: Option<String>,
    },
    UpToDate,
    CheckFailed(String),
    Restarting,
}

impl UpdateStatus {
    pub(crate) fn is_busy(&self) -> bool {
        matches!(self, Self::Checking | Self::Downloading { .. })
    }

    pub(crate) fn apply(&mut self, event: UpdateEvent) {
        match (event, &mut *self) {
            (UpdateEvent::Available(release), Self::Checking) => *self = Self::Available(release),
            (UpdateEvent::UpToDate, Self::Checking) => *self = Self::UpToDate,
            (UpdateEvent::Error(error), Self::Checking) => *self = Self::CheckFailed(error),
            (
                UpdateEvent::Progress { downloaded, total },
                Self::Downloading {
                    downloaded: bytes,
                    total: size,
                    ..
                },
            ) => {
                *bytes = downloaded;
                *size = total;
            }
            (UpdateEvent::Ready(staged), Self::Downloading { .. }) => {
                *self = Self::Ready {
                    staged,
                    error: None,
                }
            }
            (UpdateEvent::Error(error), Self::Downloading { release, .. }) => {
                *self = Self::DownloadFailed {
                    release: release.clone(),
                    error,
                };
            }
            _ => {}
        }
    }

    pub(crate) fn progress(&self) -> Option<f32> {
        let Self::Downloading {
            downloaded, total, ..
        } = self
        else {
            return None;
        };
        Some(if *total == 0 {
            0.
        } else {
            (*downloaded as f32 / *total as f32 * 100.).min(100.)
        })
    }
}

#[derive(Debug)]
pub struct StagedUpdate {
    executable: PathBuf,
    staged: Option<PathBuf>,
}

impl StagedUpdate {
    /// On success the replacement helper owns the staged file. On error it
    /// remains available so the user can retry without downloading again.
    pub fn install(&mut self) -> anyhow::Result<()> {
        let staged = self
            .staged
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("update already started"))?;
        launch_replacement_helper(staged, &self.executable)?;
        self.staged = None;
        Ok(())
    }
}

impl Drop for StagedUpdate {
    fn drop(&mut self) {
        if let Some(staged) = self.staged.take() {
            let _ = std::fs::remove_file(staged);
        }
    }
}

#[derive(Deserialize)]
struct GithubRelease {
    tag_name: String,
    assets: Vec<GithubAsset>,
}

#[derive(Deserialize)]
struct GithubAsset {
    name: String,
    browser_download_url: String,
    size: u64,
}

/// Checks GitHub Releases without invoking `gh.exe`. Results are delivered to
/// the UI through the supplied channel.
pub fn check_for_update(events: Sender<UpdateEvent>) {
    spawn_worker("logd-update-check", events, |_| {
        Ok(match fetch_manual_release()? {
            Some(release) => UpdateEvent::Available(release),
            None => UpdateEvent::UpToDate,
        })
    });
}

/// Downloads beside the running executable without replacing it or exiting.
pub fn download_update(release: ManualRelease, events: Sender<UpdateEvent>) {
    spawn_worker("logd-update-download", events, move |events| {
        download_and_stage(&release, events).map(UpdateEvent::Ready)
    });
}

fn spawn_worker(
    name: &str,
    events: Sender<UpdateEvent>,
    work: impl FnOnce(&Sender<UpdateEvent>) -> anyhow::Result<UpdateEvent> + Send + 'static,
) {
    let on_error = events.clone();
    if let Err(error) = std::thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            let event = work(&events).unwrap_or_else(|error| UpdateEvent::Error(error.to_string()));
            let _ = events.send(event);
        })
    {
        let _ = on_error.send(UpdateEvent::Error(error.to_string()));
    }
}

fn fetch_manual_release() -> anyhow::Result<Option<ManualRelease>> {
    let url =
        format!("https://api.github.com/repos/{GITHUB_OWNER}/{GITHUB_REPOSITORY}/releases/latest");
    let mut response = github_agent(Duration::from_secs(12))
        .get(&url)
        .header("User-Agent", USER_AGENT)
        .call()?;
    let body = response.body_mut().read_to_string()?;
    let release: GithubRelease = serde_json::from_str(&body)?;
    select_release(release, env!("CARGO_PKG_VERSION"), platform_asset_name())
}

fn github_agent(timeout: Duration) -> ureq::Agent {
    ureq::Agent::config_builder()
        .https_only(true)
        .timeout_global(Some(timeout))
        .build()
        .into()
}

fn select_release(
    release: GithubRelease,
    current: &str,
    asset_name: &str,
) -> anyhow::Result<Option<ManualRelease>> {
    let current = semver::Version::parse(current)?;
    let latest_text = release.tag_name.trim_start_matches(['v', 'V']);
    let latest = semver::Version::parse(latest_text)?;
    if latest <= current {
        return Ok(None);
    }

    let asset = release
        .assets
        .into_iter()
        .find(|asset| asset.name == asset_name)
        .ok_or_else(|| {
            anyhow::anyhow!(
                "release {} 缺少当前平台资源 {}",
                release.tag_name,
                asset_name
            )
        })?;
    let expected_url = format!(
        "https://github.com/{GITHUB_OWNER}/{GITHUB_REPOSITORY}/releases/download/{}/{asset_name}",
        release.tag_name
    );
    anyhow::ensure!(
        asset.browser_download_url == expected_url && asset.size > 0,
        "发布资源的下载地址或大小无效"
    );
    Ok(Some(ManualRelease {
        version: release.tag_name,
        download_url: asset.browser_download_url,
        size: asset.size,
    }))
}

fn platform_asset_name() -> &'static str {
    #[cfg(windows)]
    {
        "logd.exe"
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        "logd-aarch64-apple-darwin.zip"
    }
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        "logd-x86_64-apple-darwin.zip"
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        "logd"
    }
}

fn download_and_stage(
    release: &ManualRelease,
    events: &Sender<UpdateEvent>,
) -> anyhow::Result<StagedUpdate> {
    let executable = std::env::current_exe()?;
    if detect_install_method(&executable) == InstallMethod::DevBuild {
        anyhow::bail!("开发版本不能覆盖自身，请使用发布版测试更新");
    }
    let staged = staged_update_path(&executable);
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&staged)?;
    let update = StagedUpdate {
        executable,
        staged: Some(staged),
    };
    download_file(release, file, events)?;
    #[cfg(target_os = "macos")]
    let update = stage_macos_binary(update)?;
    Ok(update)
}

// The macOS release publishes a ZIP containing the standalone binary. Extract
// only that one entry to a new file; no archive paths are written to disk.
#[cfg(target_os = "macos")]
fn stage_macos_binary(archive: StagedUpdate) -> anyhow::Result<StagedUpdate> {
    let zip = archive
        .staged
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("missing staged update archive"))?;
    let staged = zip.with_extension("bin");
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&staged)?;
    let update = StagedUpdate {
        executable: archive.executable.clone(),
        staged: Some(staged),
    };
    let status = std::process::Command::new("/usr/bin/unzip")
        .arg("-p")
        .arg(zip)
        .arg("logd")
        .stdout(file.try_clone()?)
        .status()?;
    anyhow::ensure!(
        status.success() && file.metadata()?.len() > 0,
        "无法解压 macOS 更新包中的 logd"
    );
    file.sync_all()?;
    Ok(update)
}

fn staged_update_path(executable: &Path) -> PathBuf {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let extension = executable.extension().and_then(|value| value.to_str());
    let stem = format!(".logd-update-{}-{nonce}", std::process::id());
    let name = match extension {
        Some(extension) => format!("{stem}.{extension}"),
        None => stem,
    };
    executable.with_file_name(name)
}

fn download_file(
    release: &ManualRelease,
    mut file: File,
    events: &Sender<UpdateEvent>,
) -> anyhow::Result<()> {
    let mut response = github_agent(Duration::from_secs(600))
        .get(&release.download_url)
        .header("User-Agent", USER_AGENT)
        .call()?;
    write_payload(
        response.body_mut().as_reader(),
        &mut file,
        release.size,
        events,
    )?;
    file.sync_all()?;
    Ok(())
}

fn write_payload(
    mut reader: impl Read,
    mut target: impl Write,
    total: u64,
    events: &Sender<UpdateEvent>,
) -> anyhow::Result<()> {
    let mut buffer = [0_u8; 64 * 1024];
    let mut downloaded = 0_u64;
    let mut last_report = Instant::now();
    loop {
        let count = reader.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        downloaded += count as u64;
        anyhow::ensure!(downloaded <= total, "下载大小超过预期的 {total} 字节");
        target.write_all(&buffer[..count])?;
        if downloaded == total || last_report.elapsed() >= Duration::from_millis(50) {
            events.send(UpdateEvent::Progress { downloaded, total })?;
            last_report = Instant::now();
        }
    }
    anyhow::ensure!(
        downloaded == total,
        "下载大小不匹配：预期 {total} 字节，实际 {downloaded} 字节"
    );
    Ok(())
}

#[cfg(windows)]
fn launch_replacement_helper(
    staged: &std::path::Path,
    executable: &std::path::Path,
) -> anyhow::Result<()> {
    use std::os::windows::process::CommandExt as _;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let script = concat!(
        "$ErrorActionPreference = 'Stop'; ",
        "Wait-Process -Id ([int]$env:LOGD_UPDATE_PID) -ErrorAction SilentlyContinue; ",
        "Move-Item -LiteralPath $env:LOGD_UPDATE_SOURCE -Destination $env:LOGD_UPDATE_TARGET -Force; ",
        "Start-Process -FilePath $env:LOGD_UPDATE_TARGET"
    );
    std::process::Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-Command",
            script,
        ])
        .env("LOGD_UPDATE_PID", std::process::id().to_string())
        .env("LOGD_UPDATE_SOURCE", staged)
        .env("LOGD_UPDATE_TARGET", executable)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidate() -> GithubRelease {
        let name = platform_asset_name();
        GithubRelease {
            tag_name: "v1.2.3".into(),
            assets: vec![GithubAsset {
                name: name.into(),
                browser_download_url: format!("https://github.com/{GITHUB_OWNER}/{GITHUB_REPOSITORY}/releases/download/v1.2.3/{name}"),
                size: 3,
            }],
        }
    }

    #[test]
    fn only_newer_official_platform_assets_are_offered() {
        let name = platform_asset_name();
        assert!(select_release(candidate(), "1.2.3", name)
            .unwrap()
            .is_none());
        assert!(select_release(candidate(), "1.3.0", name)
            .unwrap()
            .is_none());
        assert_eq!(
            select_release(candidate(), "1.0.0", name)
                .unwrap()
                .unwrap()
                .version,
            "v1.2.3"
        );
        assert!(select_release(candidate(), "1.0.0", "other-asset").is_err());
        let mut invalid = candidate();
        invalid.assets[0].browser_download_url = "https://example.invalid/logd".into();
        assert!(select_release(invalid, "1.0.0", name).is_err());
    }

    #[test]
    fn partial_or_overlong_download_is_rejected() {
        let (events, received) = std::sync::mpsc::channel();
        for bytes in [b"ab".as_slice(), b"abcd".as_slice()] {
            assert!(write_payload(bytes, Vec::new(), 3, &events).is_err());
        }
        assert!(received.try_recv().is_err());
    }

    #[test]
    fn ready_state_keeps_verified_bytes_separate_until_install_is_requested() {
        let release = select_release(candidate(), "1.0.0", platform_asset_name())
            .unwrap()
            .unwrap();
        let mut state = UpdateStatus::Checking;
        state.apply(UpdateEvent::Available(release.clone()));
        assert!(matches!(state, UpdateStatus::Available(_)));
        state = UpdateStatus::Downloading {
            release,
            downloaded: 0,
            total: 3,
        };
        state.apply(UpdateEvent::Progress {
            downloaded: 1,
            total: 3,
        });
        assert!((state.progress().unwrap() - 33.33333).abs() < 0.001);

        let executable = staged_update_path(&std::env::temp_dir().join("logd-test.exe"));
        let staged = staged_update_path(&executable);
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&staged)
            .unwrap();
        let payload = StagedUpdate {
            executable: executable.clone(),
            staged: Some(staged.clone()),
        };
        let (events, received) = std::sync::mpsc::channel();
        write_payload(b"abc".as_slice(), file, 3, &events).unwrap();
        state.apply(received.try_recv().unwrap());
        assert_eq!(state.progress(), Some(100.));
        state.apply(UpdateEvent::Ready(payload));
        assert!(matches!(state, UpdateStatus::Ready { error: None, .. }));
        assert!(!state.is_busy());
        assert_eq!(std::fs::read(&staged).unwrap(), b"abc");
        assert!(!executable.exists());
        drop(state);
        assert!(!staged.exists());
    }

    #[test]
    fn download_failure_keeps_the_same_release_for_retry() {
        let release = select_release(candidate(), "1.0.0", platform_asset_name())
            .unwrap()
            .unwrap();
        let mut state = UpdateStatus::Downloading {
            release,
            downloaded: 1,
            total: 3,
        };
        state.apply(UpdateEvent::Error("offline".into()));
        assert!(
            matches!(&state, UpdateStatus::DownloadFailed { release, error } if release.version == "v1.2.3" && error == "offline")
        );
        assert!(!state.is_busy());
    }
}

#[cfg(unix)]
fn launch_replacement_helper(
    staged: &std::path::Path,
    executable: &std::path::Path,
) -> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(staged, std::fs::Permissions::from_mode(0o755))?;
    std::process::Command::new("sh")
        .args(["-c", "while kill -0 \"$1\" 2>/dev/null; do sleep 0.1; done; mv -f \"$2\" \"$3\" && exec \"$3\"", "logd-updater"])
        .arg(std::process::id().to_string())
        .arg(staged)
        .arg(executable)
        .spawn()?;
    Ok(())
}
