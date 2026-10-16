//! App-owned diagnostics launcher. Deliberately outside the worker kill-on-close
//! job so a desktop crash can still be observed and its evidence saved.
#[cfg(windows)]
pub fn start(root: &std::path::Path) -> anyhow::Result<()> {
    use std::{os::windows::process::CommandExt, process::{Command, Stdio}};
    let diagnostics = root.join("diagnostics");
    std::fs::create_dir_all(&diagnostics)?;
    let script = diagnostics.join("watch-desktop.ps1");
    archiver_engine::db::atomic_write_text(&script, include_str!("../../scripts/watch-desktop.ps1"))?;
    let stderr = std::fs::OpenOptions::new().create(true).append(true)
        .open(diagnostics.join("monitor-launcher.stderr.log"))?;
    Command::new(std::env::current_exe()?)
        .arg("--archiver-monitor").arg(script).arg(diagnostics)
        .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::from(stderr))
        .creation_flags(0x08000000).spawn()?;
    Ok(())
}

pub fn run(args: &[String]) -> anyhow::Result<()> {
    #[cfg(windows)]
    {
        use std::{os::windows::process::CommandExt, process::Command};
        anyhow::ensure!(args.len() == 2, "Monitor requires script and diagnostics paths");
        let status = Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"])
            .arg(&args[0]).arg("-Executable").arg(std::env::current_exe()?)
            .arg("-Diagnostics").arg(&args[1]).arg("-Background")
            .creation_flags(0x08000000).status()?;
        anyhow::ensure!(status.success(), "Diagnostics watcher exited with {status}");
    }
    #[cfg(not(windows))]
    let _ = args;
    Ok(())
}
