//! Update check and installer download: compares this version with the latest
//! release on GitHub (drafts and pre-releases don't count), downloads the MSI
//! installer of a newer release, and hands it to a helper that installs it
//! after Typr exits and starts the new version again.

use futures_util::StreamExt;
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::io::AsyncWriteExt;

use crate::net;

/// The repository releases come from
pub const RELEASES_PAGE: &str = "https://github.com/neodym121/typr/releases";
const RELEASES_DOWNLOAD_PREFIX: &str = "https://github.com/neodym121/typr/releases/download/";
const LATEST_RELEASE_API: &str = "https://api.github.com/repos/neodym121/typr/releases/latest";
const CHECK_TIMEOUT: Duration = Duration::from_secs(20);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(600);

/// A release newer than this build.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct UpdateInfo {
    /// e.g. "2.1.0"
    pub version: String,
    /// The release page
    pub url: String,
    /// The MSI installer asset of the release, when it has one
    pub installer_url: Option<String>,
    pub installer_name: Option<String>,
    pub installer_size: Option<u64>,
}

/// `major.minor.patch` of "v2.0.1", "2.0" or "2.0.1-beta" (pre-release
/// suffixes are ignored).
fn parse_version(text: &str) -> Option<(u64, u64, u64)> {
    let core = text.trim().trim_start_matches(['v', 'V']);
    let core = core.split(['-', '+']).next()?;
    let mut parts = core.split('.').map(|part| part.trim().parse::<u64>());
    let major = parts.next()?.ok()?;
    let minor = parts.next().unwrap_or(Ok(0)).ok()?;
    let patch = parts.next().unwrap_or(Ok(0)).ok()?;
    Some((major, minor, patch))
}

pub fn is_newer(candidate: &str, current: &str) -> bool {
    match (parse_version(candidate), parse_version(current)) {
        (Some(candidate), Some(current)) => candidate > current,
        _ => false,
    }
}

/// The latest release if it is newer than this build, `None` if Typr is up
/// to date.
pub async fn check() -> Result<Option<UpdateInfo>, String> {
    let response = net::client()?
        .get(LATEST_RELEASE_API)
        .header("Accept", "application/vnd.github+json")
        .timeout(CHECK_TIMEOUT)
        .send()
        .await
        .map_err(|e| format!("Update check failed: {}", net::describe_error(&e)))?;
    let release = net::read_json("GitHub", response).await?;
    update_from_release(&release, env!("CARGO_PKG_VERSION"))
}

fn update_from_release(
    release: &serde_json::Value,
    current: &str,
) -> Result<Option<UpdateInfo>, String> {
    let tag = release["tag_name"]
        .as_str()
        .ok_or_else(|| "The latest release on GitHub has no tag".to_string())?;
    if !is_newer(tag, current) {
        log::info!("Typr is up to date (v{}, latest release {})", current, tag);
        return Ok(None);
    }
    let version = tag.trim_start_matches(['v', 'V']).to_string();
    let url = release["html_url"]
        .as_str()
        .filter(|url| url.starts_with(RELEASES_PAGE))
        .map(str::to_string)
        .unwrap_or_else(|| format!("{}/tag/{}", RELEASES_PAGE, tag));
    let installer = release["assets"].as_array().and_then(|assets| {
        assets.iter().find_map(|asset| {
            let name = asset["name"].as_str()?;
            let url = asset["browser_download_url"].as_str()?;
            let lower = name.to_ascii_lowercase();
            if !lower.ends_with(".msi")
                || !name.starts_with("Typr_")
                || !url.starts_with(RELEASES_DOWNLOAD_PREFIX)
            {
                return None;
            }
            Some((
                name.to_string(),
                url.to_string(),
                asset["size"].as_u64(),
            ))
        })
    });
    let (installer_name, installer_url, installer_size) = match installer {
        Some((name, url, size)) => (Some(name), Some(url), size),
        None => (None, None, None),
    };
    log::info!("Typr {} is available (this is v{})", version, current);
    Ok(Some(UpdateInfo {
        version,
        url,
        installer_url,
        installer_name,
        installer_size,
    }))
}

fn is_safe_msi_name(name: &str) -> bool {
    name.len() > 4
        && name.to_ascii_lowercase().ends_with(".msi")
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        && !name.contains("..")
}

pub fn installer_path(update: &UpdateInfo) -> Result<PathBuf, String> {
    let name = update
        .installer_name
        .as_deref()
        .ok_or_else(|| "This release has no installer to download".to_string())?;
    if !is_safe_msi_name(name) {
        return Err(format!("Unexpected installer name: {}", name));
    }
    Ok(std::env::temp_dir().join("typr-update").join(name))
}

fn is_msi_file(path: &Path) -> bool {
    use std::io::Read;
    let mut header = [0u8; 8];
    std::fs::File::open(path)
        .and_then(|mut file| file.read_exact(&mut header))
        .is_ok()
        && header == [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1]
}

/// Downloads the release's MSI installer to the temporary update folder and
/// returns its path. A complete download from an earlier attempt is reused.
pub async fn download_installer(
    update: &UpdateInfo,
    mut progress: impl FnMut(u64, Option<u64>),
) -> Result<PathBuf, String> {
    let url = update
        .installer_url
        .as_deref()
        .ok_or_else(|| "This release has no installer to download".to_string())?;
    if !url.starts_with(RELEASES_DOWNLOAD_PREFIX) {
        return Err("Unexpected update download address".to_string());
    }
    let path = installer_path(update)?;
    if let Ok(meta) = std::fs::metadata(&path) {
        let complete = meta.is_file()
            && meta.len() > 0
            && update.installer_size.map_or(true, |size| meta.len() == size);
        if complete && is_msi_file(&path) {
            return Ok(path);
        }
        let _ = std::fs::remove_file(&path);
    }
    let parent = path
        .parent()
        .ok_or_else(|| "Invalid update folder".to_string())?;
    tokio::fs::create_dir_all(parent)
        .await
        .map_err(|e| format!("Failed to create the update folder: {}", e))?;
    let part = path.with_extension("msi.part");
    let response = net::client()?
        .get(url)
        .timeout(DOWNLOAD_TIMEOUT)
        .send()
        .await
        .map_err(|e| format!("Update download failed: {}", net::describe_error(&e)))?;
    let status = response.status();
    if !status.is_success() {
        return Err(format!("Update download failed: HTTP {}", status));
    }
    let total = response.content_length().or(update.installer_size);
    let mut file = tokio::fs::File::create(&part)
        .await
        .map_err(|e| format!("Failed to create the update file: {}", e))?;
    let mut stream = response.bytes_stream();
    let mut downloaded = 0u64;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| format!("Update download failed: {}", net::describe_error(&e)))?;
        file.write_all(&chunk)
            .await
            .map_err(|e| format!("Failed to save the update: {}", e))?;
        downloaded += chunk.len() as u64;
        progress(downloaded, total);
    }
    file.flush()
        .await
        .map_err(|e| format!("Failed to save the update: {}", e))?;
    drop(file);
    if let Some(expected) = update.installer_size {
        if expected > 0 && downloaded != expected {
            let _ = std::fs::remove_file(&part);
            return Err(format!(
                "Update download is incomplete ({} of {} bytes)",
                downloaded, expected
            ));
        }
    }
    if !is_msi_file(&part) {
        let _ = std::fs::remove_file(&part);
        return Err("The downloaded file is not an installer".to_string());
    }
    if path.exists() {
        let _ = std::fs::remove_file(&path);
    }
    tokio::fs::rename(&part, &path)
        .await
        .map_err(|e| format!("Failed to finish the update download: {}", e))?;
    Ok(path)
}

/// Starts a hidden PowerShell helper that waits for this process to exit, runs
/// the MSI installer passively, then opens the updated Typr (or the old one if
/// the install was cancelled or failed). The caller exits right after this.
#[cfg(target_os = "windows")]
pub fn launch_installer(installer: &Path) -> Result<(), String> {
    let old_exe = std::env::current_exe()
        .map_err(|e| format!("Couldn't find Typr's executable: {}", e))?;
    let new_exe = installed_exe_path();
    let folder = installer
        .parent()
        .ok_or_else(|| "Invalid update path".to_string())?;
    let script_path = folder.join("apply-update.ps1");
    const SCRIPT: &str = r#"$ErrorActionPreference = 'SilentlyContinue'
$pidToWait = [int]$env:TYPR_UPDATE_PID
while (Get-Process -Id $pidToWait -ErrorAction SilentlyContinue) { Start-Sleep -Milliseconds 100 }
$msi = $env:TYPR_UPDATE_MSI
$newExe = $env:TYPR_UPDATE_NEW_EXE
$oldExe = $env:TYPR_UPDATE_OLD_EXE
$p = Start-Process -FilePath 'msiexec.exe' -ArgumentList ('/i "' + $msi + '" /passive /norestart') -Wait -PassThru
if (($p.ExitCode -eq 0 -or $p.ExitCode -eq 3010 -or $p.ExitCode -eq 1641) -and (Test-Path -LiteralPath $newExe)) {
    Start-Process -FilePath $newExe -WorkingDirectory (Split-Path $newExe)
} elseif (Test-Path -LiteralPath $oldExe) {
    Start-Process -FilePath $oldExe
}
Remove-Item -LiteralPath $msi -Force -ErrorAction SilentlyContinue
Remove-Item -LiteralPath $PSCommandPath -Force -ErrorAction SilentlyContinue
"#;
    std::fs::write(&script_path, SCRIPT)
        .map_err(|e| format!("Failed to prepare the update installer: {}", e))?;
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut command = Command::new("powershell.exe");
    command
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
        ])
        .arg(&script_path)
        .env("TYPR_UPDATE_PID", std::process::id().to_string())
        .env("TYPR_UPDATE_MSI", installer)
        .env("TYPR_UPDATE_NEW_EXE", &new_exe)
        .env("TYPR_UPDATE_OLD_EXE", &old_exe)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW);
    command
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("Failed to start the update installer: {}", e))
}

#[cfg(target_os = "windows")]
fn installed_exe_path() -> PathBuf {
    std::env::var_os("ProgramFiles")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Program Files"))
        .join("Typr")
        .join("typr.exe")
}

#[cfg(not(target_os = "windows"))]
pub fn launch_installer(_installer: &Path) -> Result<(), String> {
    Err("Automatic updates are supported on Windows only".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_version() {
        assert_eq!(parse_version("v2.0.1"), Some((2, 0, 1)));
        assert_eq!(parse_version("2.0"), Some((2, 0, 0)));
        assert_eq!(parse_version("v3.1.0-beta.2"), Some((3, 1, 0)));
        assert_eq!(parse_version("latest"), None);
    }

    #[test]
    fn test_is_newer() {
        assert!(is_newer("v2.0.1", "2.0.0"));
        assert!(is_newer("v2.1.0", "2.0.9"));
        assert!(is_newer("v10.0.0", "9.9.9"));
        assert!(!is_newer("v2.0.0", "2.0.0"));
        assert!(!is_newer("v1.3.0", "2.0.0"));
        assert!(!is_newer("nonsense", "2.0.0"));
    }

    #[test]
    fn test_update_from_release_picks_msi_asset() {
        let release = serde_json::json!({
            "tag_name": "v2.1.0",
            "html_url": "https://github.com/neodym121/typr/releases/tag/v2.1.0",
            "assets": [
                {
                    "name": "Typr_2.1.0_x64_portable.exe",
                    "browser_download_url": "https://github.com/neodym121/typr/releases/download/v2.1.0/Typr_2.1.0_x64_portable.exe",
                    "size": 30000000
                },
                {
                    "name": "Typr_2.1.0_x64.msi",
                    "browser_download_url": "https://github.com/neodym121/typr/releases/download/v2.1.0/Typr_2.1.0_x64.msi",
                    "size": 12345678
                }
            ]
        });
        let update = update_from_release(&release, "2.0.0").unwrap().unwrap();
        assert_eq!(update.version, "2.1.0");
        assert_eq!(update.installer_name.as_deref(), Some("Typr_2.1.0_x64.msi"));
        assert_eq!(
            update.installer_url.as_deref(),
            Some("https://github.com/neodym121/typr/releases/download/v2.1.0/Typr_2.1.0_x64.msi")
        );
        assert_eq!(update.installer_size, Some(12345678));
        assert_eq!(installer_path(&update).unwrap().file_name().unwrap(), "Typr_2.1.0_x64.msi");
    }

    #[test]
    fn test_update_from_release_without_installer() {
        let release = serde_json::json!({
            "tag_name": "v2.1.0",
            "html_url": "https://github.com/neodym121/typr/releases/tag/v2.1.0",
            "assets": []
        });
        let update = update_from_release(&release, "2.0.0").unwrap().unwrap();
        assert!(update.installer_url.is_none());
        assert!(installer_path(&update).is_err());
    }

    #[test]
    fn test_unsafe_installer_names_rejected() {
        assert!(is_safe_msi_name("Typr_2.1.0_x64.msi"));
        assert!(!is_safe_msi_name("../evil.msi"));
        assert!(!is_safe_msi_name("evil.exe"));
        assert!(!is_safe_msi_name("a b.msi"));
        assert!(!is_safe_msi_name("..msi"));
    }
}
