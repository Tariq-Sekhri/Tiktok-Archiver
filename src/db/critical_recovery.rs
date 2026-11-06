use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::db::{atomic_write_text, ensure_file, state_dir};

#[derive(Debug, Default, Serialize, Deserialize)]
struct CriticalRecoveryState {
    #[serde(default)]
    recovery_pending: bool,
}

fn state_path() -> PathBuf {
    state_dir().join("critical_recovery.json")
}

fn save(state: &CriticalRecoveryState) -> Result<()> {
    let path = state_path();
    ensure_file(&path, "{}")?;
    atomic_write_text(&path, &serde_json::to_string_pretty(state)?)
}

pub fn kill_archiver_chrome() -> Result<usize> {
    let root = state_dir();
    kill_chrome_for_profiles(&[
        root.join("tiktok_profile"),
        root.join("public_downloader_profile"),
        root.join("snaptik_downloader_profile"),
    ])
}

// The desktop keeps discovery and downloads open together. Recover only the
// profile being launched, so a failed provider cannot kill the signed-in tab.
pub fn kill_chrome_for_profile(profile: &Path) -> Result<usize> {
    let root = state_dir();
    anyhow::ensure!(
        [
            "tiktok_profile",
            "public_downloader_profile",
            "snaptik_downloader_profile"
        ]
        .iter()
        .any(|name| root.join(name) == profile),
        "Refusing Chrome cleanup outside an archiver browser profile"
    );
    kill_chrome_for_profiles(&[profile.to_path_buf()])
}

pub fn record_poll_success() {
    let path = state_path();
    if crate::db::data_exists(&path).unwrap_or(false) {
        if let Err(e) = save(&CriticalRecoveryState::default()) {
            eprintln!(
                "[CriticalRecovery] failed to clear recovery state after a successful poll: {e:#}"
            );
        }
    }
}

#[derive(Debug, Deserialize)]
struct ChromeProcess {
    #[serde(rename = "ProcessId")]
    pid: u32,
    #[serde(rename = "ParentProcessId")]
    parent: u32,
    #[serde(rename = "CommandLine")]
    command: Option<String>,
}

fn uses_profile(command: &str, profile: &Path) -> bool {
    // Exact argument matching protects personal Chrome and similarly named
    // profiles belonging to another checkout; substring matching is unsafe.
    let argument = regex::Regex::new(r#"(?:^|\s)(?:"--user-data-dir=([^"]+)"|--user-data-dir="([^"]+)"|--user-data-dir=([^"\s]+))"#).unwrap();
    let Some(captures) = argument.captures(command) else {
        return false;
    };
    let Some(value) = captures
        .get(1)
        .or_else(|| captures.get(2))
        .or_else(|| captures.get(3))
    else {
        return false;
    };
    let normalize = |value: &str| {
        value
            .replace('/', "\\")
            .trim_end_matches('\\')
            .to_ascii_lowercase()
    };
    normalize(value.as_str()) == normalize(&profile.to_string_lossy())
}

#[cfg(windows)]
fn chrome_processes() -> Result<Vec<ChromeProcess>> {
    // Windows can retain terminated processes in CIM while another process
    // still holds a child handle. Exclude those before verifying cleanup.
    let script = "ConvertTo-Json -Compress -InputObject @(Get-CimInstance Win32_Process -Filter \"Name='chrome.exe'\" -ErrorAction Stop | Where-Object { $chromeProcess=Get-Process -Id $_.ProcessId -ErrorAction SilentlyContinue; $chromeProcess -and -not $chromeProcess.HasExited } | Select-Object ProcessId,ParentProcessId,CommandLine)";
    let mut output_cmd = Command::new("powershell.exe");
    output_cmd.args([
        "-NoProfile",
        "-NonInteractive",
        "-WindowStyle",
        "Hidden",
        "-Command",
        script,
    ]);
    output_cmd.creation_flags(0x08000000);
    let output = output_cmd
        .output()
        .context("failed to enumerate Chrome processes for critical recovery")?;
    if !output.status.success() {
        anyhow::bail!(
            "failed to enumerate Chrome processes for critical recovery: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    serde_json::from_slice(&output.stdout).context("invalid Chrome process inventory")
}

#[cfg(windows)]
fn owned_chrome(profiles: &[PathBuf]) -> Result<Vec<ChromeProcess>> {
    Ok(chrome_processes()?
        .into_iter()
        .filter(|process| {
            process.command.as_deref().is_some_and(|command| {
                profiles
                    .iter()
                    .any(|profile| uses_profile(command, profile))
            })
        })
        .collect())
}

#[cfg(windows)]
fn kill_chrome_for_profiles(profiles: &[PathBuf]) -> Result<usize> {
    let owned = owned_chrome(profiles)?;
    if owned.is_empty() {
        return Ok(0);
    }
    taskkill_roots(&owned)?;
    // Never claim recovery merely because taskkill was attempted. taskkill /F
    // returns before Chrome has fully exited, so give stragglers a few seconds
    // (re-killing them) before reporting the profile as still locked.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let remaining = owned_chrome(profiles)?;
        if remaining.is_empty() {
            return Ok(owned.len());
        }
        if std::time::Instant::now() >= deadline {
            let pids = remaining.iter().map(|p| p.pid).collect::<Vec<_>>();
            anyhow::bail!("Archiver Chrome cleanup incomplete; remaining PIDs: {pids:?}");
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
        taskkill_roots(&remaining)?;
    }
}

#[cfg(windows)]
fn taskkill_roots(owned: &[ChromeProcess]) -> Result<()> {
    // Kill roots with their whole tree, including children without a profile
    // argument. Orphan children with a matching argument are roots too.
    for process in owned
        .iter()
        .filter(|p| !owned.iter().any(|parent| parent.pid == p.parent))
    {
        let mut kill_cmd = Command::new("taskkill");
        kill_cmd.args(["/PID", &process.pid.to_string(), "/T", "/F"]);
        kill_cmd.creation_flags(0x08000000);
        let _result = kill_cmd.output().with_context(|| {
            format!(
                "failed to terminate archiver-owned Chrome pid {}",
                process.pid
            )
        })?;
        // taskkill can report an error for children that exited during /T.
        // The verified remaining-process inventory is authoritative.
    }
    Ok(())
}

#[cfg(not(windows))]
fn kill_chrome_for_profiles(_profiles: &[PathBuf]) -> Result<usize> {
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleanup_matches_only_the_exact_profile_argument() {
        let profile = Path::new(r"C:\App Data\state\public_downloader_profile");
        assert!(uses_profile(
            r#"chrome.exe --user-data-dir="C:\App Data\state\public_downloader_profile" --headless"#,
            profile
        ));
        assert!(uses_profile(
            r#"chrome.exe "--user-data-dir=C:\App Data\state\public_downloader_profile""#,
            profile
        ));
        assert!(!uses_profile(
            r#"chrome.exe --user-data-dir="C:\App Data\state\public_downloader_profile-other""#,
            profile
        ));
        assert!(!uses_profile(
            r#"chrome.exe --user-data-dir="C:\Users\me\Google\Chrome\User Data""#,
            profile
        ));
        assert!(!uses_profile(
            r#"chrome.exe https://example.test/C:\App Data\state\public_downloader_profile"#,
            profile
        ));
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "launches isolated Chrome processes to verify orphan cleanup"]
    fn orphan_cleanup_preserves_other_profiles() {
        use std::time::Duration;
        let root = std::env::temp_dir().join(format!("tta-cleanup-test-{}", std::process::id()));
        let target = root.join("public_downloader_profile");
        let neighbor = root.join("public_downloader_profile-other");
        let chrome = headless_chrome::browser::default_executable().unwrap();
        let launch = |profile: &Path| {
            let mut command = Command::new(&chrome);
            command
                .args(["--headless", "--no-first-run", "--remote-debugging-port=0"])
                .arg(format!("--user-data-dir={}", profile.display()))
                .arg("about:blank")
                .creation_flags(0x08000000)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            command.spawn().unwrap()
        };
        let mut target_child = launch(&target);
        let mut neighbor_child = launch(&neighbor);
        std::thread::sleep(Duration::from_secs(3));
        let result = kill_chrome_for_profiles(&[target.clone()]);
        let neighbor_alive = neighbor_child.try_wait().unwrap().is_none();
        let target_stopped = target_child.try_wait().unwrap().is_some();
        let cleanup = kill_chrome_for_profiles(&[target, neighbor]);
        assert!(cleanup.is_ok(), "{cleanup:?}");
        assert!(result.unwrap() > 0);
        assert!(target_stopped);
        assert!(neighbor_alive);
        let _ = std::fs::remove_dir_all(root);
    }
}
