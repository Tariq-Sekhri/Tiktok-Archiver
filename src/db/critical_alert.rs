use std::process::Command;

const MAX_ALERT_CHARS: usize = 3500;

pub fn alert_critical_failure(message: &str) {
    // Desktop workers must keep the critical-failure popup too: Activity alone
    // cannot replace the blocking acknowledgement before polling resumes.
    let body = truncate(message);
    #[cfg(windows)]
    windows_message_box(&body);
    #[cfg(not(windows))]
    unix_try_notify(&body);
}

fn truncate(message: &str) -> String {
    if message.chars().count() > MAX_ALERT_CHARS {
        message.chars().take(MAX_ALERT_CHARS).collect::<String>() + "…"
    } else {
        message.to_string()
    }
}

#[cfg(windows)]
fn windows_message_box(body: &str) {
    let title = "Tiktok-Archiver - action required";
    let mut cmd = Command::new("powershell.exe");
    cmd.env("TTA_CRITICAL_MSG", body);
    cmd.env("TTA_CRITICAL_TITLE", title);
    cmd.args([
        "-NoProfile",
        "-Sta",
        "-WindowStyle",
        "Hidden",
        "-Command",
        "Add-Type -AssemblyName System.Windows.Forms; [System.Windows.Forms.MessageBox]::Show($env:TTA_CRITICAL_MSG, $env:TTA_CRITICAL_TITLE, [System.Windows.Forms.MessageBoxButtons]::OK, [System.Windows.Forms.MessageBoxIcon]::Error, [System.Windows.Forms.MessageBoxDefaultButton]::Button1, [System.Windows.Forms.MessageBoxOptions]::ServiceNotification)",
    ]);
    let _ = cmd.status();
}

#[cfg(not(windows))]
fn unix_try_notify(body: &str) {
    let _ = Command::new("notify-send")
        .args([
            "-u",
            "critical",
            "-a",
            "Tiktok-Archiver",
            "Critical failure",
            body,
        ])
        .spawn();
}
