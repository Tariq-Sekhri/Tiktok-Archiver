use std::{
    process,
    sync::OnceLock,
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

use crate::db::{config::load_tracked_accounts, tray_state};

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
    let unread_item = MenuItem::with_id("unread", "New videos: 0", false, None);
    let account_heading = MenuItem::new("Tracked users", false, None);
    let account_items = load_tracked_accounts()
        .unwrap_or_default()
        .into_iter()
        .map(|username| {
            let visible_name = username.trim_start_matches('@').to_string();
            let item = MenuItem::with_id(
                format!("account:{visible_name}"),
                format!("{visible_name} | 0"),
                false,
                None,
            );
            (visible_name, item)
        })
        .collect::<Vec<_>>();
    let status_item = MenuItem::with_id("status", "Polling: running", false, None);
    let restart_item = MenuItem::with_id("restart", "Restart TTA", true, None);
    let stop_item = MenuItem::with_id("stop", "Stop TTA", true, None);
    let start_item = MenuItem::with_id("start", "Start TTA", false, None);

    let _ = menu.append_items(&[&unread_item, &account_heading]);
    for (_, item) in &account_items {
        let _ = menu.append(item);
    }
    let _ = menu.append_items(&[
        &PredefinedMenuItem::separator(),
        &status_item,
        &restart_item,
        &stop_item,
        &start_item,
    ]);

    let mut tray_icon: Option<TrayIcon> = None;
    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::WaitUntil(Instant::now() + REFRESH_INTERVAL);

        match event {
            Event::NewEvents(StartCause::Init) => {
                tray_icon = match TrayIconBuilder::new()
                    .with_tooltip("TTA — 0 new videos")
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
                    // Show the exact same menu for either button, so the icon
                    // acts as a toggle: the next click dismisses the open menu.
                    unsafe { menu.attach_menu_subclass_for_hwnd(icon.window_handle() as isize) };
                    crate::db::logger::Log::info(
                        "TTA tray ready: left/right click opens the activity menu".to_string(),
                    );
                    refresh_menu(
                        icon,
                        &unread_item,
                        &account_items,
                        &status_item,
                        &stop_item,
                        &start_item,
                    );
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
                    refresh_menu(
                        icon,
                        &unread_item,
                        &account_items,
                        &status_item,
                        &stop_item,
                        &start_item,
                    );
                    // This returns only when the menu has been dismissed, so its
                    // list remains visible before the unread notification resets.
                    unsafe {
                        menu.show_context_menu_for_hwnd(icon.window_handle() as isize, None);
                    }
                    let _ = tray_state::clear_unread_downloads();
                    refresh_menu(
                        icon,
                        &unread_item,
                        &account_items,
                        &status_item,
                        &stop_item,
                        &start_item,
                    );
                }
            }
            Event::UserEvent(UserEvent::Menu(event)) if event.id == restart_item.id() => {
                // PM2 owns the deployed process. A non-zero exit makes it replace
                // this executable cleanly, including its tray thread.
                process::exit(1);
            }
            Event::UserEvent(UserEvent::Menu(event)) if event.id == stop_item.id() => {
                let _ = tray_state::set_polling_enabled(false);
                if let Some(icon) = tray_icon.as_ref() {
                    refresh_menu(
                        icon,
                        &unread_item,
                        &account_items,
                        &status_item,
                        &stop_item,
                        &start_item,
                    );
                }
            }
            Event::UserEvent(UserEvent::Menu(event)) if event.id == start_item.id() => {
                let _ = tray_state::set_polling_enabled(true);
                if let Some(icon) = tray_icon.as_ref() {
                    refresh_menu(
                        icon,
                        &unread_item,
                        &account_items,
                        &status_item,
                        &stop_item,
                        &start_item,
                    );
                }
            }
            Event::NewEvents(StartCause::ResumeTimeReached { .. }) => {
                if let Some(icon) = tray_icon.as_ref() {
                    refresh_menu(
                        icon,
                        &unread_item,
                        &account_items,
                        &status_item,
                        &stop_item,
                        &start_item,
                    );
                }
            }
            _ => {}
        }
    });
}

fn refresh_menu(
    tray_icon: &TrayIcon,
    unread_item: &MenuItem,
    account_items: &[(String, MenuItem)],
    status_item: &MenuItem,
    stop_item: &MenuItem,
    start_item: &MenuItem,
) {
    let state = tray_state::snapshot();
    let unread_total: u64 = state.unread_by_username.values().sum();
    unread_item.set_text(format!("New videos: {unread_total}"));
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
    let _ = tray_icon.set_tooltip(Some(format!("TTA — {unread_total} new video(s)")));
    let _ = tray_icon.set_icon(Some(icon_for(unread_total)));
}

fn icon_for(unread_total: u64) -> Icon {
    const SIZE: u32 = 16;
    let mut pixels = base_icon_pixels().clone();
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

fn base_icon_pixels() -> &'static Vec<u8> {
    const SIZE: u32 = 16;
    static ICON_PIXELS: OnceLock<Vec<u8>> = OnceLock::new();
    ICON_PIXELS.get_or_init(|| {
        let mut decoder = png::Decoder::new(std::io::Cursor::new(include_bytes!(
            "../assets/tta-tray-icon.png"
        )));
        decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
        let mut reader = decoder
            .read_info()
            .expect("embedded TTA tray PNG is readable");
        let mut source = vec![0; reader.output_buffer_size()];
        let info = reader
            .next_frame(&mut source)
            .expect("embedded TTA tray PNG decodes");
        let source = &source[..info.buffer_size()];
        assert_eq!(
            info.color_type,
            png::ColorType::Rgba,
            "TTA tray PNG must be RGBA"
        );
        let mut resized = vec![0; (SIZE * SIZE * 4) as usize];
        for y in 0..SIZE {
            for x in 0..SIZE {
                let source_x = x * info.width / SIZE;
                let source_y = y * info.height / SIZE;
                let source_index = ((source_y * info.width + source_x) * 4) as usize;
                let target_index = ((y * SIZE + x) * 4) as usize;
                resized[target_index..target_index + 4]
                    .copy_from_slice(&source[source_index..source_index + 4]);
            }
        }
        resized
    })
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
