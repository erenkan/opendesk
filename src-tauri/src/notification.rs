//! Native notifications.
//!
//! On macOS we talk to `UNUserNotificationCenter` directly.
//! `tauri-plugin-notification` uses the deprecated `NSUserNotification` API
//! there, which shows a generic bell for apps without a Dock icon, and it
//! reports permission as granted without ever asking macOS for it.

#[cfg(target_os = "macos")]
pub use macos::{request_permission, send};

#[cfg(target_os = "macos")]
mod macos {
    use block2::RcBlock;
    use objc2::rc::Retained;
    use objc2::runtime::Bool;
    use objc2_foundation::{NSArray, NSBundle, NSError, NSString, NSURL};
    use objc2_user_notifications::{
        UNAuthorizationOptions, UNMutableNotificationContent, UNNotificationAttachment,
        UNNotificationRequest, UNUserNotificationCenter,
    };
    use tauri::path::BaseDirectory;
    use tauri::{AppHandle, Emitter, Manager};

    use crate::events::{DeskErrorPayload, EVT_ERROR};

    /// `currentNotificationCenter` aborts the process outside an `.app`
    /// bundle, which is how `tauri dev` runs.
    fn center() -> Option<Retained<UNUserNotificationCenter>> {
        let bundled = NSBundle::mainBundle()
            .bundlePath()
            .to_string()
            .ends_with(".app");
        bundled.then(UNUserNotificationCenter::currentNotificationCenter)
    }

    /// Ask macOS for permission. It only prompts the first time; later calls
    /// report the stored answer. Tells the UI if notifications are off.
    pub fn request_permission(app: &AppHandle) {
        let Some(center) = center() else {
            log::warn!("notifications need the bundled .app, skipping");
            return;
        };
        let app = app.clone();
        let done = RcBlock::new(move |granted: Bool, _err: *mut NSError| {
            log::info!("notification permission granted: {}", granted.as_bool());
            if !granted.as_bool() {
                let _ = app.emit(
                    EVT_ERROR,
                    DeskErrorPayload {
                        code: "notifications_off".into(),
                        message: "The reminder cannot notify you. Allow OpenDesk in \
                                  System Settings → Notifications."
                            .into(),
                        recoverable: true,
                    },
                );
            }
        });
        center.requestAuthorizationWithOptions_completionHandler(
            UNAuthorizationOptions::Alert | UNAuthorizationOptions::Sound,
            &done,
        );
    }

    pub fn send(app: &AppHandle, title: &str, body: &str) -> Result<(), String> {
        let center = center().ok_or("notifications need the bundled .app")?;

        let content = UNMutableNotificationContent::new();
        content.setTitle(&NSString::from_str(title));
        content.setBody(&NSString::from_str(body));
        if let Some(icon) = icon_attachment(app) {
            content.setAttachments(&NSArray::from_retained_slice(&[icon]));
        }

        let id = NSString::from_str(&format!("opendesk-{}", uuid::Uuid::new_v4()));
        let request =
            UNNotificationRequest::requestWithIdentifier_content_trigger(&id, &content, None);
        let done = RcBlock::new(|err: *mut NSError| {
            // SAFETY: macOS passes either null or a valid error.
            if let Some(err) = unsafe { err.as_ref() } {
                log::warn!("notification not delivered: {err}");
            }
        });
        center.addNotificationRequest_withCompletionHandler(&request, Some(&done));
        Ok(())
    }

    fn icon_attachment(app: &AppHandle) -> Option<Retained<UNNotificationAttachment>> {
        let path = ["icon.png", "icon.icns"]
            .iter()
            .filter_map(|name| app.path().resolve(name, BaseDirectory::Resource).ok())
            .find(|p| p.exists())?;
        let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
        // SAFETY: no options dictionary is passed.
        unsafe {
            UNNotificationAttachment::attachmentWithIdentifier_URL_options_error(
                &NSString::from_str("opendesk-icon"),
                &url,
                None,
            )
        }
        .map_err(|e| log::warn!("notification icon failed: {e}"))
        .ok()
    }
}

#[cfg(not(target_os = "macos"))]
pub fn request_permission(_app: &tauri::AppHandle) {}

#[cfg(not(target_os = "macos"))]
pub fn send(app: &tauri::AppHandle, title: &str, body: &str) -> Result<(), String> {
    use tauri_plugin_notification::NotificationExt;

    app.notification()
        .builder()
        .title(title)
        .body(body)
        .show()
        .map_err(|e| e.to_string())
}
