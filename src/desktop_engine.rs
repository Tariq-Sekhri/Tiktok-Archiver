//! Desktop adapter: reuse the existing modules, with no replacement downloader.
//! Workers run in their own process because the original engine exits on fatal errors.
pub mod browser;
pub mod core;
pub mod db;
pub mod discord;
pub mod discover;
pub mod download;
pub mod quality;

use std::sync::OnceLock;
pub static DEV_MODE: OnceLock<bool> = OnceLock::new();
#[derive(Debug)]
pub enum RunMode {
    Login,
    Default,
    Dev,
    Retry(Vec<i64>),
    RecheckFavorites(Vec<i64>),
}

fn print_how_to_use_and_exit(reason: &str) -> ! {
    db::logger::Log::critical_fail(reason.to_string());
}

/// The desktop provides login confirmation through the child's stdin; the
/// original login flow and session validation remain the authority.
pub fn run_worker(args: &[String]) -> anyhow::Result<()> {
    let mode = args.first().map(String::as_str).unwrap_or("watch");
    let ids = || -> anyhow::Result<Vec<i64>> {
        let values = args
            .iter()
            .skip(1)
            .map(|s| s.parse())
            .collect::<Result<Vec<_>, _>>()?;
        anyhow::ensure!(!values.is_empty(), "Choose at least one video ID");
        Ok(values)
    };
    let _ = DEV_MODE.set(mode == "dev" || mode == "retry" || mode == "download-link");
    // A manual quality-only operation never starts the Discord worker. Keep
    // blocking provider requests outside the async runtime as in scheduled checks.
    if mode == "quality-check" {
        return quality::check_selected(&ids()?);
    }
    let runtime = tokio::runtime::Runtime::new()?;
    runtime.block_on(async {
        match mode {
            "login" => discover::login().await,
            "retry" => core::retry_videos(&ids()?),
            "recheck-favorites" => discover::reset_favorite_cache(&ids()?).map(|_| ()),
            // Library single-video downloader: args are <username> <video id>.
            "download-link" => match args {
                [_, username, id] => core::download_link(username, id.parse()?),
                _ => anyhow::bail!("Choose one TikTok video link"),
            },
            "watch" | "dev" => {
                let cookies = browser::load_cookie_params()?;
                anyhow::ensure!(
                    browser::cookie_params_have_session(&cookies),
                    "Sign into TikTok from Settings before starting the watcher"
                );
                discord::start_worker();
                // Both loops belong to this worker; immediate desktop controls
                // terminate both and their child processes together.
                std::thread::Builder::new().name("download-queue".into())
                    .spawn(download::continuous_queue)?;
                core::default_loop().await;
                Ok(())
            }
            _ => anyhow::bail!("Unknown worker operation"),
        }
    })
}
