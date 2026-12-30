use tauri::image::Image;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::path::BaseDirectory;
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager};

pub fn create(app: &AppHandle) -> tauri::Result<()> {
    let icon = load_icon(app)?;

    let show = MenuItem::with_id(app, "show", "Show OpenDesk", true, None::<&str>)?;
    let sep = PredefinedMenuItem::separator(app)?;
    let quit = MenuItem::with_id(app, "quit", "Quit OpenDesk", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&show, &sep, &quit])?;

    let tray = TrayIconBuilder::with_id("tray")
        .icon(icon)
        .icon_as_template(true)
        .tooltip("OpenDesk")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id.as_ref() {
            "show" => show_popover(app),
            "quit" => app.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button,
                button_state,
                rect,
                ..
            } = event
            {
                if toggles_panel(button, button_state) {
                    toggle_popover(tray.app_handle(), Some(rect));
                }
                #[cfg(target_os = "macos")]
                if (button, button_state) == (MouseButton::Right, MouseButtonState::Down) {
                    if let Err(e) = detached_menu::open(tray) {
                        log::warn!("tray menu failed: {e}");
                    }
                }
            }
        })
        .build(app)?;
    #[cfg(target_os = "macos")]
    detached_menu::detach(&tray)?;
    #[cfg(not(target_os = "macos"))]
    let _ = tray;
    Ok(())
}

fn toggles_panel(button: MouseButton, state: MouseButtonState) -> bool {
    (button, state) == (MouseButton::Left, MouseButtonState::Up)
}

/// macOS 27 opens an attached menu on every click and never reports the click,
/// so a left click could not open the panel. Keep the menu off the status item
/// and attach it only while a right click shows it.
///
/// tray-icon 0.25.1 does the same. Remove this once Tauri is at 2.12 or later.
#[cfg(target_os = "macos")]
mod detached_menu {
    use std::cell::RefCell;

    use objc2::rc::Retained;
    use objc2_app_kit::NSMenu;
    use objc2_foundation::MainThreadMarker;
    use tauri::tray::TrayIcon;

    thread_local! {
        /// Only touched on the main thread.
        static MENU: RefCell<Option<Retained<NSMenu>>> = const { RefCell::new(None) };
    }

    pub fn detach(tray: &TrayIcon) -> tauri::Result<()> {
        tray.with_inner_tray_icon(|tray| {
            let (Some(item), Some(mtm)) = (tray.ns_status_item(), MainThreadMarker::new()) else {
                return;
            };
            MENU.set(item.menu(mtm));
            item.setMenu(None);
        })
    }

    pub fn open(tray: &TrayIcon) -> tauri::Result<()> {
        tray.with_inner_tray_icon(|tray| {
            let (Some(item), Some(mtm)) = (tray.ns_status_item(), MainThreadMarker::new()) else {
                return;
            };
            let Some(button) = item.button(mtm) else {
                return;
            };
            item.setMenu(MENU.with_borrow(Clone::clone).as_deref());
            // Blocks until the menu closes.
            unsafe { button.performClick(None) };
            item.setMenu(None);
        })
    }
}

fn load_icon(app: &AppHandle) -> tauri::Result<Image<'static>> {
    // Prefer the bundled resource at runtime; during dev fall back to the
    // icon we include at compile time so builds never depend on pnpm
    // having copied resources first.
    if let Ok(path) = app
        .path()
        .resolve("icons/tray-icon.png", BaseDirectory::Resource)
    {
        if path.exists() {
            return Image::from_path(path);
        }
    }
    Image::from_bytes(include_bytes!("../icons/tray-icon.png"))
}

#[cfg(target_os = "macos")]
fn show_popover(app: &AppHandle) {
    crate::panel::show(app);
}

#[cfg(target_os = "macos")]
fn toggle_popover(app: &AppHandle, _rect: Option<tauri::Rect>) {
    crate::panel::toggle(app);
}

#[cfg(not(target_os = "macos"))]
fn show_popover(app: &AppHandle) {
    show_popover_other(app, None);
}

#[cfg(not(target_os = "macos"))]
fn toggle_popover(app: &AppHandle, rect: Option<tauri::Rect>) {
    let Some(w) = app.get_webview_window("main") else {
        return;
    };
    if w.is_visible().unwrap_or(false) {
        let _ = w.hide();
        let _ = tauri::Emitter::emit(app, crate::events::EVT_PANEL_VISIBILITY, false);
    } else {
        show_popover_other(app, rect);
    }
}

#[cfg(not(target_os = "macos"))]
fn show_popover_other(app: &AppHandle, rect: Option<tauri::Rect>) {
    let Some(w) = app.get_webview_window("main") else {
        return;
    };

    if let Some(rect) = rect {
        if let Some(pos) = place_under_tray_rect(&w, &rect) {
            let _ = w.set_position(pos);
        }
    }
    let _ = w.show();
    let _ = w.set_focus();
    let _ = tauri::Emitter::emit(app, crate::events::EVT_PANEL_VISIBILITY, true);
}

#[cfg(not(target_os = "macos"))]
fn place_under_tray_rect(
    window: &tauri::WebviewWindow,
    rect: &tauri::Rect,
) -> Option<tauri::Position> {
    use tauri::{PhysicalPosition, Position as TPosition};

    let (ix, iy, iw, _ih) = match (rect.position, rect.size) {
        (tauri::Position::Physical(p), tauri::Size::Physical(s)) => {
            (p.x as f64, p.y as f64, s.width as f64, s.height as f64)
        }
        (tauri::Position::Logical(p), tauri::Size::Logical(s)) => {
            let scale = window.scale_factor().unwrap_or(1.0);
            (p.x * scale, p.y * scale, s.width * scale, s.height * scale)
        }
        _ => return None,
    };

    let outer = window.outer_size().ok()?;
    let panel_w = outer.width as f64;

    let center_x = ix + iw / 2.0;
    let x = (center_x - panel_w / 2.0).round() as i32;
    // Windows tray is usually at bottom — prefer placing ABOVE the icon.
    let y = (iy - outer.height as f64 - 6.0).max(0.0).round() as i32;

    Some(TPosition::Physical(PhysicalPosition::new(x, y)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_released_left_click_toggles_the_panel() {
        assert!(toggles_panel(MouseButton::Left, MouseButtonState::Up));
        assert!(!toggles_panel(MouseButton::Left, MouseButtonState::Down));
        assert!(!toggles_panel(MouseButton::Right, MouseButtonState::Up));
    }
}
