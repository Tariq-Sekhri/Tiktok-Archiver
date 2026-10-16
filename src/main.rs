//v1
pub mod browser;
mod core;
mod db;
mod discord;
mod discover;
mod download;
mod quality;
mod story;
mod tray;

use crate::core::{default_loop, retry_videos};
use crate::db::check_state;
use crate::db::logger::Log;
use crate::discover::{login, reset_favorite_cache};
use std::sync::OnceLock;
use std::{env, process};

//v1
#[derive(Debug)]
pub enum RunMode {
    Login,
    Default,
    Dev,
    Retry(Vec<i64>),
    RecheckFavorites(Vec<i64>),
}
//v1
fn print_usage_and_exit() -> ! {
    eprintln!("  no args = default mode");
    eprintln!(
        "  login   = explicitly run login flow (for switching accounts or refreshing cookies)"
    );
    eprintln!("  recheck-favorites <video_id>... = remove only those Favorites cache records");
    eprintln!("  dev     = default mode with visible browser and verbose console tracing");
    eprintln!("  retry <video_id>... = retry exact videos once through configured HD providers");
    process::exit(1);
}
//v1
fn parse_args() -> RunMode {
    let args: Vec<String> = env::args().collect();
    if let Some(arg) = args.get(1) {
        match arg.as_str() {
            "login" => RunMode::Login,
            "dev" => RunMode::Dev,
            "retry" => {
                let ids = args
                    .iter()
                    .skip(2)
                    .map(|value| {
                        value
                            .parse::<i64>()
                            .unwrap_or_else(|_| print_usage_and_exit())
                    })
                    .collect::<Vec<_>>();
                if ids.is_empty() {
                    print_usage_and_exit();
                }
                RunMode::Retry(ids)
            }
            "recheck-favorites" => {
                let ids = args
                    .iter()
                    .skip(2)
                    .map(|value| {
                        value
                            .parse::<i64>()
                            .unwrap_or_else(|_| print_usage_and_exit())
                    })
                    .collect::<Vec<_>>();
                if ids.is_empty() {
                    print_usage_and_exit();
                }
                RunMode::RecheckFavorites(ids)
            }
            _ => print_usage_and_exit(),
        }
    } else {
        RunMode::Default
    }
}
//v1
fn print_how_to_use_and_exit(reason: &str) -> ! {
    eprintln!("\n[State Check] {}\n", reason);
    eprintln!("How to use, in order:");
    eprintln!("  1) run");
    eprintln!("     - On first run, this will prompt you to log in and save cookies into `state/saved_cookies.json`");
    eprintln!("  2) update config.yaml");
    eprintln!("     - Choose which accounts you want to track and optionally change download_dir.");
    eprintln!("  3) run");
    eprintln!("     - Default mode: poll and download through the signed-in Chrome session.");
    eprintln!("  4) cargo run dev");
    eprintln!("     - Debug mode: run default loop but show browser windows.");
    eprintln!("  5) cargo run login");
    eprintln!("     - Explicitly run the login flow to switch accounts or refresh cookies.");
    Log::critical_fail(reason.to_string());
}
pub static DEV_MODE: OnceLock<bool> = OnceLock::new();

//v1
#[tokio::main]
async fn main() {
    let mode = parse_args();
    Log::console(format!("Tiktok-Archiver 2.0.0 | Run Mode:{:?}", mode));
    let _ = DEV_MODE.set(matches!(mode, RunMode::Dev | RunMode::Retry(_)));
    check_state(&mode).await;
    match mode {
        RunMode::Login => login().await.unwrap_or_else(|e| {
            let msg = format!("Error logging in: {}", e);
            Log::critical_fail(msg.clone());
        }),
        RunMode::Default => {
            discord::start_worker();
            tray::start();
            default_loop().await;
        }
        RunMode::Dev => {
            discord::start_worker();
            tray::start();
            default_loop().await;
        }
        RunMode::Retry(ids) => retry_videos(&ids).unwrap_or_else(|e| {
            Log::critical_fail(format!("Targeted browser retry failed: {e:#}"));
        }),
        RunMode::RecheckFavorites(ids) => {
            reset_favorite_cache(&ids).unwrap_or_else(|e| {
                Log::critical_fail(format!("Favorites cache reset failed: {e:#}"));
            });
        }
    }
}
