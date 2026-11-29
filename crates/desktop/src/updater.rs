//! Installer mode (`repohive --install-update <package>`, Linux only).
//!
//! The app downloads and verifies a package, starts itself in this mode and
//! quits. This window installs the package (`pkexec apt-get`), starts the new
//! version and closes. After a failure it offers to start the old version.

use std::path::PathBuf;

use anyhow::Context;
use infrastructure::updates;
use slint::ComponentHandle;

use crate::UpdaterWindow;

pub fn run(package: PathBuf) -> anyhow::Result<()> {
    let window = UpdaterWindow::new().context("failed to create updater window")?;
    window.set_package_name(
        package
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
            .into(),
    );
    window.on_close_requested(|| {
        let _ = slint::quit_event_loop();
    });
    let weak = window.as_weak();
    window.on_launch_app(move || match updates::launch_installed() {
        Ok(()) => {
            let _ = slint::quit_event_loop();
        }
        Err(error) => {
            if let Some(window) = weak.upgrade() {
                window.set_state("failed".into());
                window.set_detail(error.to_string().into());
            }
        }
    });

    let weak = window.as_weak();
    std::thread::spawn(move || {
        let result = updates::install_package(&package);
        if result.is_ok() {
            // The downloaded package is no longer needed.
            let _ = std::fs::remove_file(&package);
        }
        let _ = weak.upgrade_in_event_loop(move |window| {
            let failed = |detail: String| {
                window.set_state("failed".into());
                window.set_detail(detail.into());
            };
            match result {
                Ok(()) => match updates::launch_installed() {
                    Ok(()) => {
                        let _ = slint::quit_event_loop();
                    }
                    Err(error) => failed(error.to_string()),
                },
                Err(error) => failed(error.to_string()),
            }
        });
    });

    window.run().context("updater event loop failed")
}
