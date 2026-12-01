//! Tells the user that a session needs them: a desktop notification, and the
//! number of waiting sessions on the application icon (the launcher of GNOME
//! docks and KDE Plasma, the taskbar button on Windows).

use notify_rust::{Notification, NotificationResponse};

/// Shows a notification; `on_click` runs on its own thread when the user
/// clicks it.
pub fn notify(summary: String, body: String, on_click: impl FnOnce() + Send + 'static) {
    let spawned = std::thread::Builder::new()
        .name("notification".into())
        .spawn(move || {
            let mut notification = Notification::new();
            notification
                .appname("RepoHive")
                .summary(&summary)
                .body(&body_text(&body));
            #[cfg(all(unix, not(target_os = "macos")))]
            notification
                .icon("repohive")
                .hint(notify_rust::Hint::DesktopEntry("repohive".into()))
                // Clicking the notification invokes the default action.
                .action("default", "RepoHive");
            let handle = match notification.show() {
                Ok(handle) => handle,
                Err(error) => {
                    tracing::debug!("notification not shown: {error}");
                    return;
                }
            };
            let mut clicked = false;
            let _ = handle.wait_for_response(|response: &NotificationResponse| {
                clicked = matches!(
                    response,
                    NotificationResponse::Default | NotificationResponse::Action(_)
                );
            });
            if clicked {
                on_click();
            }
        });
    if let Err(error) = spawned {
        tracing::debug!("notification thread not started: {error}");
    }
}

/// The body of a notification. Linux notification servers read a subset of
/// HTML there, and the text comes from session titles and folder names.
fn body_text(text: &str) -> String {
    if cfg!(all(unix, not(target_os = "macos"))) {
        text.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    } else {
        text.to_owned()
    }
}

/// Marks a window as wanting attention (its taskbar or panel button
/// flashes until the window gets the focus), or takes the mark back. Only on
/// X11 and Windows: on Wayland the compositor would show a notification of
/// its own.
pub fn request_attention(window: &slint::Window, on: bool) {
    use slint::winit_030::WinitWindowAccessor;
    use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use slint::winit_030::winit::window::UserAttentionType;
    window.with_winit_window(|winit| {
        let supported = winit.window_handle().is_ok_and(|handle| {
            matches!(
                handle.as_raw(),
                RawWindowHandle::Xlib(_) | RawWindowHandle::Xcb(_) | RawWindowHandle::Win32(_)
            )
        });
        if supported && (!on || !winit.has_focus()) {
            winit.request_user_attention(on.then_some(UserAttentionType::Informational));
        }
    });
}

/// Shows `count` on the application icon; 0 hides it.
pub fn set_badge(count: u32, windows: &[&slint::Window]) {
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let _ = windows;
        launcher::set(count);
    }
    #[cfg(windows)]
    taskbar::set(count, windows);
    #[cfg(not(any(windows, all(unix, not(target_os = "macos")))))]
    let _ = (count, windows);
}

/// The Unity launcher API: a D-Bus signal that docks match to the
/// application by its .desktop file.
#[cfg(all(unix, not(target_os = "macos")))]
mod launcher {
    use std::collections::HashMap;
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::mpsc::{Sender, channel};

    use zbus::Variant;

    const APP_URI: &str = "application://repohive.desktop";
    const PATH: &str = "/com/canonical/unity/launcherentry/repohive";
    const INTERFACE: &str = "com.canonical.Unity.LauncherEntry";

    static SENDER: OnceLock<Option<Sender<u32>>> = OnceLock::new();

    pub fn set(count: u32) {
        static LAST: AtomicU32 = AtomicU32::new(u32::MAX);
        if LAST.swap(count, Ordering::Relaxed) == count {
            return;
        }
        let sender = SENDER.get_or_init(|| {
            let (sender, receiver) = channel::<u32>();
            std::thread::Builder::new()
                .name("launcher-badge".into())
                .spawn(move || {
                    // The dock forgets the count when this connection closes,
                    // so it stays open for the life of the program.
                    let connection = match zbus::block_on(zbus::Connection::session()) {
                        Ok(connection) => connection,
                        Err(error) => {
                            tracing::debug!("no session bus for the launcher badge: {error}");
                            return;
                        }
                    };
                    for count in receiver {
                        let properties: HashMap<&str, Variant> = HashMap::from([
                            ("count", Variant::from(i64::from(count))),
                            ("count-visible", Variant::from(count > 0)),
                        ]);
                        let sent = zbus::block_on(connection.emit_signal(
                            None::<zbus::names::BusName>,
                            PATH,
                            INTERFACE,
                            "Update",
                            &(APP_URI, properties),
                        ));
                        if let Err(error) = sent {
                            tracing::debug!("launcher badge not sent: {error}");
                        }
                    }
                })
                .ok()
                .map(|_| sender)
        });
        if let Some(sender) = sender {
            let _ = sender.send(count);
        }
    }
}

/// An overlay icon (a dot) on the taskbar button of every window.
#[cfg(windows)]
mod taskbar {
    use std::cell::RefCell;

    use slint::winit_030::WinitWindowAccessor;
    use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    };
    use windows::Win32::UI::Shell::{ITaskbarList3, TaskbarList};
    use windows::Win32::UI::WindowsAndMessaging::{CreateIcon, HICON};
    use windows::core::{HSTRING, PCWSTR};

    const SIZE: i32 = 16;

    thread_local! {
        static STATE: RefCell<Option<(ITaskbarList3, HICON)>> = const { RefCell::new(None) };
    }

    pub fn set(count: u32, windows: &[&slint::Window]) {
        STATE.with(|state| {
            let mut state = state.borrow_mut();
            if state.is_none() {
                *state = create();
            }
            let Some((list, icon)) = state.as_ref() else {
                return;
            };
            let description = HSTRING::from(count.to_string());
            for window in windows {
                let Some(hwnd) = hwnd(window) else { continue };
                // SAFETY: the window handle belongs to a live window of this
                // thread and the icon lives as long as the program.
                unsafe {
                    let _ = if count > 0 {
                        list.SetOverlayIcon(hwnd, *icon, &description)
                    } else {
                        list.SetOverlayIcon(hwnd, HICON::default(), PCWSTR::null())
                    };
                }
            }
        });
    }

    fn create() -> Option<(ITaskbarList3, HICON)> {
        // SAFETY: plain COM and GDI calls; failures are returned as errors.
        unsafe {
            // Already initialized by the windowing library in most cases;
            // a second call on the same thread is harmless.
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let list: ITaskbarList3 =
                CoCreateInstance(&TaskbarList, None, CLSCTX_INPROC_SERVER).ok()?;
            list.HrInit().ok()?;
            let (mask, color) = dot();
            let icon = CreateIcon(None, SIZE, SIZE, 1, 32, mask.as_ptr(), color.as_ptr()).ok()?;
            Some((list, icon))
        }
    }

    /// A filled orange circle: the AND mask (all zero, the alpha channel
    /// decides) and the BGRA pixels.
    fn dot() -> (Vec<u8>, Vec<u8>) {
        let mask = vec![0u8; (SIZE as usize).div_ceil(16) * 2 * SIZE as usize];
        let mut color = Vec::with_capacity((SIZE * SIZE * 4) as usize);
        let center = SIZE as f32 / 2.0;
        let radius = center - 1.0;
        for y in 0..SIZE {
            for x in 0..SIZE {
                let dx = x as f32 + 0.5 - center;
                let dy = y as f32 + 0.5 - center;
                let distance = (dx * dx + dy * dy).sqrt();
                let alpha = (radius + 0.5 - distance).clamp(0.0, 1.0);
                // #f59e0b with straight alpha.
                color.extend_from_slice(&[0x0b, 0x9e, 0xf5, (alpha * 255.0) as u8]);
            }
        }
        (mask, color)
    }

    fn hwnd(window: &slint::Window) -> Option<HWND> {
        window
            .with_winit_window(|winit| {
                let handle = winit.window_handle().ok()?;
                match handle.as_raw() {
                    RawWindowHandle::Win32(handle) => Some(HWND(handle.hwnd.get() as *mut _)),
                    _ => None,
                }
            })
            .flatten()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    #[cfg(all(unix, not(target_os = "macos")))]
    fn escapes_markup_in_the_body() {
        assert_eq!(
            super::body_text("<a href=\"x\">a & b</a>"),
            "&lt;a href=\"x\"&gt;a &amp; b&lt;/a&gt;"
        );
    }
}
