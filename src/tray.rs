use std::{
    process::{self, Command},
    thread,
    time::{Duration, Instant},
};

use tao::event::{Event, StartCause};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tao::platform::windows::EventLoopBuilderExtWindows;
use tray_icon::{
    menu::{ContextMenu, Menu, MenuEvent, MenuItem, PredefinedMenuItem},
    Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent,
};

use crate::db::{
    config::{config_file, load_config, load_tracked_accounts},
    tray_state,
};

const REFRESH_INTERVAL: Duration = Duration::from_secs(1);

enum UserEvent {
    Tray(TrayIconEvent),
    Menu(MenuEvent),
}

pub fn start() {
    let _ = thread::Builder::new()
        .name("tta-tray".to_string())
        .spawn(run);
}

fn run() {
    let mut event_loop_builder = EventLoopBuilder::<UserEvent>::with_user_event();
    event_loop_builder.with_any_thread(true);
    let event_loop = event_loop_builder.build();

    let proxy = event_loop.create_proxy();
    TrayIconEvent::set_event_handler(Some(move |event| {
        let _ = proxy.send_event(UserEvent::Tray(event));
    }));
    let proxy = event_loop.create_proxy();
    MenuEvent::set_event_handler(Some(move |event| {
        let _ = proxy.send_event(UserEvent::Menu(event));
    }));

    let menu = Menu::new();
    let account_heading = MenuItem::new("Tracked users", false, None);
    let mut account_items = Vec::new();
    let status_item = MenuItem::with_id("status", "Polling: running", false, None);
    let config_item = MenuItem::with_id("config", "Open config.yaml in Notepad", true, None);
    let restart_item = MenuItem::with_id("restart", "Restart TTA", true, None);
    let stop_item = MenuItem::with_id("stop", "Stop TTA", true, None);
    let start_item = MenuItem::with_id("start", "Start TTA", false, None);

    let _ = menu.append(&account_heading);
    let _ = menu.append_items(&[
        &PredefinedMenuItem::separator(),
        &status_item,
        &config_item,
        &restart_item,
        &stop_item,
        &start_item,
    ]);
    sync_account_items(&menu, &mut account_items);

    let mut tray_icon: Option<TrayIcon> = None;
    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::WaitUntil(Instant::now() + REFRESH_INTERVAL);

        match event {
            Event::NewEvents(StartCause::Init) => {
                tray_icon = match TrayIconBuilder::new()
                    .with_tooltip("TTA â€” 0 new videos")
                    .with_icon(icon_for(0))
                    .build()
                {
                    Ok(icon) => Some(icon),
                    Err(error) => {
                        crate::db::logger::Log::error(format!(
                            "TTA tray icon could not be created: {error}"
                        ));
                        None
                    }
                };
                if let Some(icon) = tray_icon.as_ref() {
                    sync_account_items(&menu, &mut account_items);
                    // Show the exact same menu for either button, so the icon
                    // acts as a toggle: the next click dismisses the open menu.
                    unsafe { menu.attach_menu_subclass_for_hwnd(icon.window_handle() as isize) };
                    crate::db::logger::Log::info(
                        "TTA tray ready: left/right click opens the activity menu".to_string(),
                    );
                    refresh_menu(icon, &account_items, &status_item, &stop_item, &start_item);
                }
            }
            Event::UserEvent(UserEvent::Tray(TrayIconEvent::Click {
                button,
                button_state,
                ..
            })) if button_state == MouseButtonState::Up
                && matches!(button, MouseButton::Left | MouseButton::Right) =>
            {
                if let Some(icon) = tray_icon.as_ref() {
                    refresh_menu(icon, &account_items, &status_item, &stop_item, &start_item);
                    // This returns only when the menu has been dismissed, so its
                    // list remains visible before the unread notification resets.
                    unsafe {
                        menu.show_context_menu_for_hwnd(icon.window_handle() as isize, None);
                    }
                    let _ = tray_state::clear_unread_downloads();
                    refresh_menu(icon, &account_items, &status_item, &stop_item, &start_item);
                }
            }
            Event::UserEvent(UserEvent::Menu(event)) if event.id == config_item.id() => {
                open_config();
            }
            Event::UserEvent(UserEvent::Menu(event)) if event.id == restart_item.id() => {
                // PM2 owns the deployed process. A non-zero exit makes it replace
                // this executable cleanly, including its tray thread.
                process::exit(1);
            }
            Event::UserEvent(UserEvent::Menu(event))
                if account_items.iter().any(|(_, item)| event.id == item.id()) =>
            {
                if let Some((username, _)) =
                    account_items.iter().find(|(_, item)| event.id == item.id())
                {
                    open_tms_folder(username);
                }
            }
            Event::UserEvent(UserEvent::Menu(event)) if event.id == stop_item.id() => {
                let _ = tray_state::set_polling_enabled(false);
                if let Some(icon) = tray_icon.as_ref() {
                    refresh_menu(icon, &account_items, &status_item, &stop_item, &start_item);
                }
            }
            Event::UserEvent(UserEvent::Menu(event)) if event.id == start_item.id() => {
                let _ = tray_state::set_polling_enabled(true);
                if let Some(icon) = tray_icon.as_ref() {
                    refresh_menu(icon, &account_items, &status_item, &stop_item, &start_item);
                }
            }
            Event::NewEvents(StartCause::ResumeTimeReached { .. }) => {
                if let Some(icon) = tray_icon.as_ref() {
                    sync_account_items(&menu, &mut account_items);
                    refresh_menu(icon, &account_items, &status_item, &stop_item, &start_item);
                }
            }
            _ => {}
        }
    });
}

/// Keep the clickable tray rows in lockstep with the accounts the poller sees.
/// The poller reloads config.yaml between cycles, so a one-time tray menu made
/// newly enabled accounts invisible (and left disabled ones clickable) until a
/// full app restart.
fn sync_account_items(menu: &Menu, account_items: &mut Vec<(String, MenuItem)>) {
    let desired_accounts = configured_tray_accounts();
    if account_items
        .iter()
        .map(|(username, _)| username)
        .eq(desired_accounts.iter())
    {
        return;
    }

    for (_, item) in account_items.drain(..) {
        let _ = menu.remove(&item);
    }

    for (position, username) in desired_accounts.into_iter().enumerate() {
        let item = MenuItem::with_id(
            format!("account:{username}"),
            format!("{username} | 0"),
            true,
            None,
        );
        // Position zero is the heading. Keep account rows directly below it,
        // ahead of the status and process controls.
        let _ = menu.insert(&item, position + 1);
        account_items.push((username, item));
    }
}

fn configured_tray_accounts() -> Vec<String> {
    let mut accounts = if load_config()
        .map(|config| config.download_fav)
        .unwrap_or(false)
    {
        vec!["fav".to_string()]
    } else {
        Vec::new()
    };
    accounts.extend(
        load_tracked_accounts()
            .unwrap_or_default()
            .into_iter()
            .map(|username| username.trim().trim_start_matches('@').to_string())
            .filter(|username| !username.is_empty()),
    );
    accounts
}

fn refresh_menu(
    tray_icon: &TrayIcon,
    account_items: &[(String, MenuItem)],
    status_item: &MenuItem,
    stop_item: &MenuItem,
    start_item: &MenuItem,
) {
    let state = tray_state::snapshot();
    let unread_total: u64 = state.unread_by_username.values().sum();
    for (username, item) in account_items {
        item.set_text(format!(
            "{username} | {}",
            state.unread_by_username.get(username).copied().unwrap_or(0)
        ));
    }
    status_item.set_text(if state.polling_enabled {
        "Polling: running"
    } else {
        "Polling: stopped"
    });
    stop_item.set_enabled(state.polling_enabled);
    start_item.set_enabled(!state.polling_enabled);
    let _ = tray_icon.set_tooltip(Some(format!("TTA â€” {unread_total} new video(s)")));
    let _ = tray_icon.set_icon(Some(icon_for(unread_total)));
}

fn open_config() {
    let result = config_file().and_then(|path| {
        Command::new("notepad.exe").arg(path).spawn()?;
        Ok(())
    });
    if let Err(error) = result {
        crate::db::logger::Log::error(format!("Could not open config.yaml in Notepad: {error:#}"));
    }
}

fn open_tms_folder(username: &str) {
    let config = load_config().ok();
    let library = config
        .as_ref()
        .and_then(|cfg| std::path::Path::new(&cfg.download_dir).file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "Tiktok Archiver".to_owned());
    let folder = match &config {
        Some(cfg) => cfg.video_folder(username, username == "fav").to_owned(),
        None if username == "fav" => "favs".to_owned(),
        None => username.to_owned(),
    };
    let url = format!(
        "http://localhost:3000/?folder={}%2F{}",
        percent_encode(&library),
        percent_encode(&folder)
    );
    if let Err(error) = Command::new("cmd.exe")
        .args(["/C", "start", "", &url])
        .spawn()
    {
        crate::db::logger::Log::error(format!("Could not open TMS folder {folder}: {error}"));
    }
}

fn percent_encode(value: &str) -> String {
    value
        .bytes()
        .flat_map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                vec![byte as char]
            }
            _ => format!("%{byte:02X}").chars().collect::<Vec<_>>(),
        })
        .collect()
}

fn icon_for(unread_total: u64) -> Icon {
    const SIZE: u32 = 16;
    let mut pixels = vec![0u8; (SIZE * SIZE * 4) as usize];
    // Source artwork: assets/tta-tray-icon.svg. Keep this pixel fallback
    // deliberately geometric so it remains crisp at 16px on Windows.
    let purple = [168, 85, 247, 255];
    // Classic download silhouette: shaft, widening arrowhead, then a
    // separated U-shaped receiving tray.
    fill_rect(&mut pixels, 7, 1, 2, 7, purple);
    // The arrowhead must narrow toward its bottom point. Widening it here
    // makes a tray icon read as an upload arrow or a bottle.
    fill_rect(&mut pixels, 3, 7, 10, 1, purple);
    fill_rect(&mut pixels, 4, 8, 8, 1, purple);
    fill_rect(&mut pixels, 5, 9, 6, 1, purple);
    fill_rect(&mut pixels, 6, 10, 4, 1, purple);
    fill_rect(&mut pixels, 7, 11, 2, 1, purple);
    fill_rect(&mut pixels, 2, 14, 12, 2, purple);
    // A compact red badge keeps the unread total visible even when the menu is
    // closed. Counts above 99 remain exact in the tooltip and menu.
    if unread_total > 0 {
        for y in 0..7 {
            for x in 9..16 {
                let index = ((y * SIZE + x) * 4) as usize;
                pixels[index..index + 4].copy_from_slice(&[222, 48, 62, 255]);
            }
        }
        let badge_text = unread_total.min(99).to_string();
        let start_x = if badge_text.len() == 1 { 11 } else { 9 };
        for (offset, digit) in badge_text.bytes().enumerate() {
            draw_badge_digit(&mut pixels, start_x + offset as u32 * 4, 1, digit);
        }
    }
    Icon::from_rgba(pixels, SIZE, SIZE).expect("valid tray icon pixels")
}

fn fill_rect(pixels: &mut [u8], x: u32, y: u32, width: u32, height: u32, color: [u8; 4]) {
    const SIZE: u32 = 16;
    for row in y..(y + height).min(SIZE) {
        for column in x..(x + width).min(SIZE) {
            let index = ((row * SIZE + column) * 4) as usize;
            pixels[index..index + 4].copy_from_slice(&color);
        }
    }
}

fn draw_badge_digit(pixels: &mut [u8], x: u32, y: u32, digit: u8) {
    const SIZE: u32 = 16;
    const GLYPHS: [[u8; 5]; 10] = [
        [0b111, 0b101, 0b101, 0b101, 0b111],
        [0b010, 0b110, 0b010, 0b010, 0b111],
        [0b111, 0b001, 0b111, 0b100, 0b111],
        [0b111, 0b001, 0b111, 0b001, 0b111],
        [0b101, 0b101, 0b111, 0b001, 0b001],
        [0b111, 0b100, 0b111, 0b001, 0b111],
        [0b111, 0b100, 0b111, 0b101, 0b111],
        [0b111, 0b001, 0b010, 0b010, 0b010],
        [0b111, 0b101, 0b111, 0b101, 0b111],
        [0b111, 0b101, 0b111, 0b001, 0b111],
    ];
    let glyph = GLYPHS[(digit - b'0') as usize];
    for (row, pattern) in glyph.into_iter().enumerate() {
        for column in 0..3 {
            if pattern & (1 << (2 - column)) != 0 {
                let index = (((y + row as u32) * SIZE + x + column) * 4) as usize;
                pixels[index..index + 4].copy_from_slice(&[255, 255, 255, 255]);
            }
        }
    }
}
