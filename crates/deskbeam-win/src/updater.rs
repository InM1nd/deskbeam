//! Self-update from GitHub Releases: finds `DeskBeam-win-x64.exe` + `SHA256SUMS.txt` in the latest release,
//! downloads to %TEMP%, verifies the SHA-256, then swaps the running exe via a detached cmd script.

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use deskbeam_core::sha256sums;
use deskbeam_core::version::Version;

use crate::lang::{t, tf};

const LATEST_RELEASE_URL: &str = "https://api.github.com/repos/InM1nd/deskbeam/releases/latest";
const EXE_ASSET: &str = "DeskBeam-win-x64.exe";
const SUMS_ASSET: &str = "SHA256SUMS.txt";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Clone, Debug)]
pub struct UpdateInfo {
    pub version: Version,
    exe_url: String,
    sums_url: String,
}

pub fn current_version() -> Version {
    Version::parse(crate::VERSION).expect("CARGO_PKG_VERSION is semver")
}

fn client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .user_agent(format!("DeskBeam/{}", crate::VERSION))
        .timeout(Duration::from_secs(300))
        .build()
        .map_err(|e| e.to_string())
}

/// The newer release, or None if up to date / nothing (complete) published yet.
pub async fn check() -> Result<Option<UpdateInfo>, String> {
    let resp = client()?
        .get(LATEST_RELEASE_URL)
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .send()
        .await
        .map_err(|e| e.to_string())?;
    match resp.status().as_u16() {
        404 => return Ok(None), // no releases yet
        403 | 429 => return Err(t("GitHub API rate limit reached. Please try again later.", "GitHub просит подождать. Попробуйте позже.").into()),
        s if !(200..300).contains(&s) => return Err(tf!("GitHub answered HTTP {s}.", "GitHub ответил ошибкой {s}.")),
        _ => {}
    }
    let body = resp.bytes().await.map_err(|e| e.to_string())?;
    let root: serde_json::Value = serde_json::from_slice(&body).map_err(|e| e.to_string())?;
    let Some(latest) = root["tag_name"].as_str().and_then(Version::parse) else { return Ok(None) };
    if latest <= current_version() {
        return Ok(None);
    }
    let mut exe_url = None;
    let mut sums_url = None;
    for asset in root["assets"].as_array().into_iter().flatten() {
        let (Some(name), Some(url)) = (asset["name"].as_str(), asset["browser_download_url"].as_str()) else { continue };
        if name.eq_ignore_ascii_case(EXE_ASSET) {
            exe_url = Some(url.to_string());
        } else if name.eq_ignore_ascii_case(SUMS_ASSET) {
            sums_url = Some(url.to_string());
        }
    }
    match (exe_url, sums_url) {
        (Some(exe_url), Some(sums_url)) => Ok(Some(UpdateInfo { version: latest, exe_url, sums_url })),
        _ => Ok(None), // release without the Windows build (yet)
    }
}

/// Downloads the new exe to %TEMP%\DeskBeam-update-<ver>.exe and verifies it against SHA256SUMS.txt.
pub async fn download(update: &UpdateInfo) -> Result<PathBuf, String> {
    let http = client()?;
    let sums = http
        .get(&update.sums_url)
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| e.to_string())?
        .text()
        .await
        .map_err(|e| e.to_string())?;
    let expected = sha256sums::find(&sums, EXE_ASSET).ok_or_else(|| format!("{SUMS_ASSET} does not list {EXE_ASSET}."))?;
    let exe = http
        .get(&update.exe_url)
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| e.to_string())?
        .bytes()
        .await
        .map_err(|e| e.to_string())?;
    let actual = sha256sums::sha256_hex(&exe);
    if !actual.eq_ignore_ascii_case(&expected) {
        return Err(tf!(
            "Checksum mismatch for the downloaded update (expected {expected}, got {actual}). The update was discarded.",
            "Контрольная сумма обновления не совпала (ожидалась {expected}, получена {actual}). Обновление не установлено."
        ));
    }
    let target = std::env::temp_dir().join(format!("DeskBeam-update-{}.exe", update.version));
    let partial = target.with_extension("exe.part");
    std::fs::write(&partial, &exe).map_err(|e| e.to_string())?;
    std::fs::rename(&partial, &target).map_err(|e| e.to_string())?;
    Ok(target)
}

/// Starts a detached cmd script that waits for this process to exit, moves the current exe to .old,
/// moves the new exe into place (rolling back on failure), deletes .old and relaunches.
/// The caller must quit right after this returns Ok.
pub fn launch_swap(new_exe: &Path) -> Result<(), String> {
    let current = std::env::current_exe().map_err(|e| format!("Cannot determine the running executable: {e}"))?;
    let pid = std::process::id();
    let temp = std::env::temp_dir();
    let script = temp.join(format!("DeskBeam-update-{pid}.cmd"));
    // UTF-8 + chcp 65001 so paths with non-ASCII user names (e.g. Cyrillic) survive.
    let lines = [
        "@echo off".to_string(),
        "chcp 65001 >NUL".to_string(),
        "setlocal".to_string(),
        format!("set \"PID={pid}\""),
        format!("set \"TARGET={}\"", current.display()),
        format!("set \"NEW={}\"", new_exe.display()),
        "set /a TRIES=0".to_string(),
        ":wait".to_string(),
        "tasklist /FI \"PID eq %PID%\" /NH 2>NUL | find \"%PID%\" >NUL".to_string(),
        "if errorlevel 1 goto swap".to_string(),
        "set /a TRIES+=1".to_string(),
        "if %TRIES% GEQ 60 goto fail".to_string(),
        "ping -n 2 127.0.0.1 >NUL".to_string(),
        "goto wait".to_string(),
        ":swap".to_string(),
        "ping -n 2 127.0.0.1 >NUL".to_string(),
        "move /Y \"%TARGET%\" \"%TARGET%.old\" >NUL || goto fail".to_string(),
        "move /Y \"%NEW%\" \"%TARGET%\" >NUL || goto rollback".to_string(),
        "del /F /Q \"%TARGET%.old\" >NUL 2>&1".to_string(),
        "start \"\" \"%TARGET%\"".to_string(),
        "goto cleanup".to_string(),
        ":rollback".to_string(),
        "move /Y \"%TARGET%.old\" \"%TARGET%\" >NUL".to_string(),
        ":fail".to_string(),
        "start \"\" \"%TARGET%\"".to_string(),
        ":cleanup".to_string(),
        "(goto) 2>NUL & del \"%~f0\"".to_string(),
    ];
    std::fs::write(&script, lines.join("\r\n") + "\r\n").map_err(|e| e.to_string())?;

    let system_root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
    std::process::Command::new(Path::new(&system_root).join("System32").join("cmd.exe"))
        .arg("/c")
        .raw_arg(format!("\"\"{}\"\"", script.display()))
        .current_dir(&temp)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}
