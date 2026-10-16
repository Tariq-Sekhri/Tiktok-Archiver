#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
mod desktop;
mod browser_dev;
mod web;
mod library;
mod stories;
mod notes;
mod updates;
mod monitor;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // Diagnostics use the application's executable and remain descendants of
    // the desktop without entering Tauri or acquiring the single-instance lock.
    if args.first().map(String::as_str) == Some("--archiver-monitor") {
        if let Err(error) = monitor::run(&args[1..]) {
            eprintln!("Diagnostics monitor failed: {error:#}");
            std::process::exit(1);
        }
        return;
    }
    // Internal worker dispatch happens before Tauri's single-instance plugin.
    // This isolates the original engine's process exits from the desktop window.
    if args.first().map(String::as_str) == Some("--archiver-worker") {
        if let Err(error) = archiver_engine::run_worker(&args[1..]) {
            eprintln!("Worker failed: {error:#}");
            std::process::exit(1);
        }
        return;
    }
    desktop::run();
}
