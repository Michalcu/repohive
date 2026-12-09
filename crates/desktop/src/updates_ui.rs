//! Update checks against the user's update server, download and install.
//!
//! Network and installation run on their own threads. A separate process
//! finishes the installation (Linux: the window in `updater.rs`, Windows: the
//! NSIS installer), so that the running app can be replaced and restarted.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use infrastructure::updates::{self, Manifest, UpdateClient, UpdateError};
use slint::ComponentHandle;

use crate::app::{App, post};
use crate::{SettingsState, Texts, WorkspaceWindow};

/// Public key that verifies update signatures (made by `release-tool keygen`).
const PUBLIC_KEY: &str = include_str!("../../../packaging/update-key.pub");
const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
/// Automatic checks: at start and then twice a day.
const CHECK_INTERVAL: Duration = Duration::from_secs(12 * 60 * 60);

#[derive(Default)]
pub struct UpdateState {
    /// The newest verified manifest when it is newer than this build.
    available: RefCell<Option<Manifest>>,
    /// Status code and detail for `Texts.update-status`.
    status: RefCell<(String, String)>,
    /// The server address the automatic check uses.
    server: Arc<Mutex<String>>,
    /// The version the user was last notified about.
    notified: RefCell<String>,
}

/// The configured update address; empty when checks are off.
fn update_url(app: &App) -> String {
    app.config
        .borrow()
        .update_url(crate::util::GITHUB_UPDATES)
        .unwrap_or_default()
}

fn client(url: &str) -> Result<UpdateClient, UpdateError> {
    UpdateClient::new(url, PUBLIC_KEY)
}

pub fn start(app: &Rc<App>) {
    *app.updates.server.lock().expect("server poisoned") = update_url(app);
    let server = app.updates.server.clone();
    let spawned = std::thread::Builder::new()
        .name("update-check".into())
        .spawn(move || {
            // Starting the app is not delayed by the check.
            std::thread::sleep(Duration::from_secs(5));
            loop {
                let url = server.lock().map(|url| url.clone()).unwrap_or_default();
                if !url.trim().is_empty() {
                    let result = client(&url).and_then(|client| client.check());
                    post(move |app| apply_check(app, result, false));
                }
                std::thread::sleep(CHECK_INTERVAL);
            }
        });
    if let Err(error) = spawned {
        tracing::error!(%error, "update check thread");
    }
}

pub fn settings_changed(app: &Rc<App>) {
    *app.updates.server.lock().expect("server poisoned") = update_url(app);
}

fn set_status(app: &App, code: &str, detail: &str) {
    *app.updates.status.borrow_mut() = (code.to_owned(), detail.to_owned());
    for workspace in app.workspaces.borrow().values() {
        show_state(app, workspace.window());
    }
    if let Some(home) = app.home.borrow().as_ref() {
        show_settings(
            app,
            &home.global::<SettingsState>(),
            &home.global::<Texts>(),
        );
        home.set_update_available(app.updates.available.borrow().is_some());
    }
}

/// Whether a newer version is known.
pub fn is_available(app: &App) -> bool {
    app.updates.available.borrow().is_some()
}

/// The update status code and detail, for diagnostics.
pub fn status(app: &App) -> (String, String) {
    app.updates.status.borrow().clone()
}

/// A desktop notification, once per version, that an update is ready.
fn notify_available(app: &App, version: &str) {
    if !app.config.borrow().notifications || *app.updates.notified.borrow() == version {
        return;
    }
    *app.updates.notified.borrow_mut() = version.to_owned();
    let texts = |texts: Texts<'_>| {
        (
            texts.invoke_update_notification_title(),
            texts.invoke_update_notification(version.into()),
        )
    };
    let text = match app.workspaces.borrow().values().next() {
        Some(workspace) => Some(texts(workspace.window().global::<Texts>())),
        None => app
            .home
            .borrow()
            .as_ref()
            .map(|home| texts(home.global::<Texts>())),
    };
    let Some((title, body)) = text else { return };
    crate::attention::notify(title.into(), body.into(), || {
        post(|app| app.show_updates());
    });
}

/// The update state on a settings page.
pub fn show_settings(app: &App, state: &SettingsState<'_>, texts: &Texts<'_>) {
    let (code, detail) = app.updates.status.borrow().clone();
    let text = texts.invoke_update_status(code.into(), detail.into());
    state.set_update_status(text);
    state.set_update_available(app.updates.available.borrow().is_some());
}

/// Shows the update state in a workspace window (badge and settings).
pub fn show_state(app: &App, window: &WorkspaceWindow) {
    show_settings(
        app,
        &window.global::<SettingsState>(),
        &window.global::<Texts>(),
    );
    window.set_version(CURRENT_VERSION.into());
    let (code, detail) = app.updates.status.borrow().clone();
    let text = window
        .global::<Texts>()
        .invoke_update_status(code.into(), detail.into());
    window.set_update_status(text);
    window.set_update_available(app.updates.available.borrow().is_some());
}

fn apply_check(app: &App, result: Result<Manifest, UpdateError>, manual: bool) {
    match result {
        Ok(manifest) if updates::is_newer(&manifest.version, CURRENT_VERSION) => {
            let code = if manifest.current_platform_asset().is_some() {
                "available"
            } else {
                "no-asset"
            };
            let version = manifest.version.clone();
            *app.updates.available.borrow_mut() = Some(manifest);
            let busy = matches!(
                app.updates.status.borrow().0.as_str(),
                "downloading" | "installing"
            );
            if !busy {
                set_status(app, code, &version);
            }
            if code == "available" {
                notify_available(app, &version);
            }
        }
        Ok(_) => {
            app.updates.available.borrow_mut().take();
            set_status(app, "current", CURRENT_VERSION);
        }
        // Automatic checks only log errors (the server may be out of reach).
        Err(error) if !manual => tracing::info!(%error, "automatic update check failed"),
        Err(error) => set_status(app, "error", &error.to_string()),
    }
}

pub fn check_now(app: &Rc<App>, url: String) {
    set_status(app, "checking", "");
    std::thread::spawn(move || {
        let result = client(&url).and_then(|client| client.check());
        post(move |app| apply_check(app, result, true));
    });
}

pub fn install(app: &Rc<App>) {
    let Some(manifest) = app.updates.available.borrow().clone() else {
        return;
    };
    let Some(asset) = manifest.current_platform_asset().cloned() else {
        set_status(app, "error", &UpdateError::NoAsset.to_string());
        return;
    };
    let Some(dir) = directories::ProjectDirs::from("", "", infrastructure::paths::APP_ID)
        .map(|dirs| dirs.cache_dir().join("updates"))
    else {
        set_status(app, "error", "no download folder");
        return;
    };
    let url = update_url(app);
    set_status(app, "downloading", &manifest.version);
    std::thread::spawn(move || {
        let downloaded = client(&url).and_then(|client| client.download(&asset, &dir, |_, _| {}));
        post(
            move |app| match downloaded.and_then(|package| updates::start_install(&package)) {
                Ok(()) => {
                    set_status(
                        app,
                        if cfg!(windows) {
                            "installing-windows"
                        } else {
                            "installing"
                        },
                        "",
                    );
                    // The running app must end so that it can be replaced.
                    let _ = slint::quit_event_loop();
                }
                Err(error) => set_status(app, "error", &error.to_string()),
            },
        );
    });
}
