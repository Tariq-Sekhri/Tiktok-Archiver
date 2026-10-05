use chrono::NaiveDateTime;
use std::cmp::PartialEq;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::process;
use std::sync::{Mutex, OnceLock};

use crate::db::critical_alert::alert_critical_failure;
use crate::db::state_dir;
use crate::DEV_MODE;

static LOG_WRITE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

pub fn dev_mode_enabled() -> bool {
    *DEV_MODE.get().unwrap_or(&false)
}

#[derive(Clone, PartialEq)]
pub enum LogLevel {
    CriticalFail,
    Error,
    Info,
    Console,
    Dev,
}

impl fmt::Display for LogLevel {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            LogLevel::CriticalFail => write!(f, "CriticalFail"),
            LogLevel::Error => write!(f, "Error"),
            LogLevel::Info => write!(f, "Info"),
            LogLevel::Console => write!(f, "Console"),
            LogLevel::Dev => write!(f, "Dev"),
        }
    }
}

pub struct Log {
    message: String,
    level: LogLevel,
    timestamp: NaiveDateTime,
}

impl Log {
    pub fn info(message: String) {
        Self::write(message, LogLevel::Info);
    }
    pub fn error(message: String) {
        Self::write(message, LogLevel::Error);
    }
    pub fn console(message: String) {
        Self::write(message, LogLevel::Console);
    }

    pub fn critical_fail(message: String) -> ! {
        // Evidence must be durable before any UI work or process exit.
        Self::write_durable(message.clone(), LogLevel::CriticalFail);
        alert_critical_failure(&message);
        process::exit(1);
    }

    pub fn pause_for_user_attention(message: String) -> bool {
        Self::write_durable(message.clone(), LogLevel::CriticalFail);
        let acknowledged = alert_critical_failure(&message);
        if acknowledged {
            Self::info("Resuming polling after the critical alert was acknowledged.".to_string());
        }
        acknowledged
    }

    pub fn dev(message: String) {
        Self::write(message, LogLevel::Dev);
    }

    pub fn dev_timing(label: &str, started: std::time::Instant) {
        Self::dev(format!(
            "[timing] {label} {}ms",
            started.elapsed().as_millis()
        ));
    }

    fn write(message: String, level: LogLevel) {
        let log = Self {
            message,
            level,
            timestamp: chrono::Local::now().naive_local(),
        };
        log_helper(log, false);
    }

    fn write_durable(message: String, level: LogLevel) {
        let log = Self {
            message,
            level,
            timestamp: chrono::Local::now().naive_local(),
        };
        log_helper(log, true);
    }
}

fn level_log_path(level: &LogLevel) -> Option<PathBuf> {
    // Desktop support uses one concise chronological log, rather than making
    // an AI read overlapping info/error files and routine browser diagnostics.
    match level {
        LogLevel::Info | LogLevel::Error | LogLevel::CriticalFail => {
            Some(state_dir().join("archiver.log"))
        }
        LogLevel::Dev if dev_mode_enabled() => Some(state_dir().join("diagnostic.log")),
        _ => None,
    }
}

fn append_level_log(path: &PathBuf, line: &str, durable: bool) -> std::io::Result<()> {
    let _guard = LOG_WRITE_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .expect("log write mutex poisoned");
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    // Bound the current log for support; retain one previous chunk for context.
    if fs::metadata(path).is_ok_and(|metadata| metadata.len() >= 64 * 1024) {
        let previous = path.with_extension("previous.log");
        if previous.exists() {
            fs::remove_file(&previous)?;
        }
        fs::rename(path, previous)?;
    }
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    writeln!(file, "{line}")?;
    if durable {
        file.sync_data()?;
    }
    Ok(())
}

fn log_helper(log: Log, durable: bool) {
    let ts_display = log.timestamp.format("%Y-%m-%d %I:%M:%S%.f %p");
    let formatted = format!("[{}]({}): {}", log.level, ts_display, log.message);

    // Detached desktop maintenance can lose its inherited console pipe. Treat
    // console output as best effort so it cannot prevent the support log write.
    match log.level {
        LogLevel::Info | LogLevel::Console => {
            let _ = writeln!(std::io::stdout(), "{formatted}");
            let _ = std::io::stdout().flush();
        }
        LogLevel::Dev if dev_mode_enabled() => {
            let _ = writeln!(std::io::stderr(), "{formatted}");
        }
        LogLevel::Dev => {}
        _ => {
            let _ = writeln!(std::io::stderr(), "{formatted}");
        }
    }

    if let Some(path) =
        level_log_path(&log.level).filter(|_| keep_for_support(&log.level, &log.message))
    {
        let code = match log.level {
            LogLevel::CriticalFail => "CRITICAL",
            LogLevel::Error => "ERROR",
            LogLevel::Dev => "DEBUG",
            _ => "INFO",
        };
        let file_line = format!(
            "{} {code} {}",
            log.timestamp.format("%Y-%m-%d %H:%M:%S"),
            compact_message(&log.message)
        );
        if let Err(e) = append_level_log(&path, &file_line, durable) {
            let _ = writeln!(
                std::io::stderr(),
                "[LoggingFailure] path={} error={e}",
                path.display()
            );
        }
    }
}

fn keep_for_support(level: &LogLevel, message: &str) -> bool {
    if *level != LogLevel::Info {
        return true;
    }
    // Keep poll results, discoveries, downloads, retries, and recovery. Routine
    // setup details still reach the supervisor so its status tracking works.
    if message.starts_with("Video ")
        && (message.contains("already on disk") || message.contains("linked from existing file"))
    {
        return false;
    }
    ![
        "browser launched:",
        "browser shutdown:",
        "browser session starting:",
        "browser session ready:",
        "exit IP:",
        "poll cycle starting",
        "poll work starting:",
        "poll work finished:",
        "[fav] signed-in profile:",
        "[ttsave-download]",
    ]
    .iter()
    .any(|prefix| message.starts_with(prefix))
}

fn compact_message(message: &str) -> String {
    let single_line = message.split_whitespace().collect::<Vec<_>>().join(" ");
    if single_line.chars().count() <= 800 {
        single_line
    } else {
        format!("{}…", single_line.chars().take(800).collect::<String>())
    }
}

#[cfg(test)]
mod support_log_tests {
    use super::*;

    #[test]
    fn routine_details_are_skipped_but_failures_and_results_are_kept() {
        assert!(!keep_for_support(
            &LogLevel::Info,
            "browser session ready: reason=poll"
        ));
        assert!(!keep_for_support(
            &LogLevel::Info,
            "poll work finished: accounts=3 errors=0"
        ));
        assert!(keep_for_support(
            &LogLevel::Info,
            "poll cycle succeeded: elapsed_ms=1000"
        ));
        assert!(keep_for_support(&LogLevel::Info, "@alice: 2 new video(s)"));
        assert!(keep_for_support(
            &LogLevel::Info,
            "Video 123 downloaded through ttsave (2000 bytes)"
        ));
        assert!(!keep_for_support(
            &LogLevel::Info,
            "Video 123 already on disk"
        ));
        assert!(keep_for_support(
            &LogLevel::Error,
            "browser session ready: failure"
        ));
        assert!(keep_for_support(&LogLevel::CriticalFail, "action required"));
    }

    #[test]
    fn messages_are_single_line_and_bounded_with_unicode_preserved() {
        assert_eq!(
            compact_message("failed:\n  video 123\t unavailable"),
            "failed: video 123 unavailable"
        );
        let long = compact_message(&"é".repeat(900));
        assert_eq!(long.chars().count(), 801);
        assert!(long.ends_with('…'));
    }
}
