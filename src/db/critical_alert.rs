use std::process::Command;

const MAX_ALERT_CHARS: usize = 3500;

pub fn alert_critical_failure(message: &str) -> bool {
    // Desktop workers must keep the critical-failure popup too: Activity alone
    // cannot replace the blocking acknowledgement before polling resumes.
    let body = truncate(message);
    #[cfg(windows)]
    return windows_message_box(&body, "Tiktok-Archiver - action required");
    #[cfg(not(windows))]
    return unix_try_notify(&body);
}

fn truncate(message: &str) -> String {
    if message.chars().count() > MAX_ALERT_CHARS {
        message.chars().take(MAX_ALERT_CHARS).collect::<String>() + "…"
    } else {
        message.to_string()
    }
}

#[cfg(windows)]
fn windows_message_box(body: &str, title: &str) -> bool {
    use std::os::windows::process::CommandExt;
    let mut cmd = Command::new("powershell.exe");
    // Desktop workers have no visible owner window. Explicit foreground and
    // topmost flags keep their blocking critical alert above the desktop UI.
    cmd.creation_flags(0x08000000);
    cmd.env("TTA_CRITICAL_MSG", body);
    cmd.env("TTA_CRITICAL_TITLE", title);
    cmd.args([
        "-NoProfile",
        "-Sta",
        "-WindowStyle",
        "Hidden",
        "-Command",
        r#"$ErrorActionPreference='Stop'; Add-Type -TypeDefinition 'using System; using System.Runtime.InteropServices; public class CriticalAlert { [DllImport("user32.dll", CharSet=CharSet.Unicode, SetLastError=true)] public static extern int MessageBoxW(IntPtr owner, string text, string title, uint flags); }'; $result=[CriticalAlert]::MessageBoxW([IntPtr]::Zero, $env:TTA_CRITICAL_MSG, $env:TTA_CRITICAL_TITLE, 0x51010); if ($result -ne 1) { exit 1 }"#,
    ]);
    // A failed popup must leave visible evidence instead of silently resuming.
    match cmd.status() {
        Ok(status) if status.success() => true,
        Ok(status) => {
            crate::db::logger::Log::error(format!(
                "Critical error popup failed with {status}; see the in-app health warning"
            ));
            false
        }
        Err(error) => {
            crate::db::logger::Log::error(format!(
                "Critical error popup could not open: {error}; see the in-app health warning"
            ));
            false
        }
    }
}

#[cfg(not(windows))]
fn unix_try_notify(body: &str) -> bool {
    Command::new("notify-send")
        .args([
            "-u",
            "critical",
            "-a",
            "Tiktok-Archiver",
            "Critical failure",
            body,
        ])
        .spawn()
        .is_ok()
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    #[ignore = "briefly displays and acknowledges an isolated native test popup"]
    fn native_critical_popup_is_visible_and_can_be_acknowledged() {
        let title = format!("TikTok Archiver recovery test {}", std::process::id());
        let observer_title = title.clone();
        let observer = std::thread::spawn(move || {
            let script = r#"
Add-Type -TypeDefinition 'using System; using System.Runtime.InteropServices; public class AlertTest { [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern IntPtr FindWindow(string c, string t); [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h); [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr h, uint m, IntPtr w, IntPtr l); }'
for ($attempt=0; $attempt -lt 100; $attempt++) {
    $window=[AlertTest]::FindWindow('#32770', $env:TTA_TEST_ALERT_TITLE)
    if ($window -ne [IntPtr]::Zero -and [AlertTest]::IsWindowVisible($window)) {
        [void][AlertTest]::PostMessage($window, 0x111, [IntPtr]1, [IntPtr]::Zero)
        exit 0
    }
    Start-Sleep -Milliseconds 100
}
exit 1
"#;
            Command::new("powershell.exe")
                .args([
                    "-NoProfile",
                    "-NonInteractive",
                    "-WindowStyle",
                    "Hidden",
                    "-Command",
                    script,
                ])
                .env("TTA_TEST_ALERT_TITLE", observer_title)
                .status()
                .unwrap()
                .success()
        });
        let acknowledged = windows_message_box("Automated recovery test: checking that critical failures display a visible native popup.", &title);
        assert!(observer.join().unwrap(), "native dialog was not visible");
        assert!(acknowledged);
    }
}
