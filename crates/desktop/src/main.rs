// Release builds on Windows run without a console window.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
mod askpass;
mod attention;
mod host;
mod keymap;
mod overview;
mod remote;
mod settings_page;
mod terminal;
mod updater;
mod updates_ui;
mod util;
mod workspace;

use std::path::PathBuf;

use anyhow::Context;
use infrastructure::paths::AppPaths;
use infrastructure::store;
use tracing_subscriber::EnvFilter;

slint::include_modules!();

/// Claude Code runs the app itself as the status line command of the
/// sessions it starts; that run only passes its input on.
pub const STATUS_LINE_FLAG: &str = "--statusline";

/// Sets the Wayland `app_id` and the X11 `WM_CLASS` to `repohive`, so that the
/// desktop pairs windows with `repohive.desktop` (icon, grouping). Must run
/// before the first window exists.
fn select_backend() {
    #[cfg(target_os = "linux")]
    {
        use slint::winit_030::winit::platform::wayland::WindowAttributesExtWayland;
        // Wayland and X11 share this field in winit; one call covers both.
        let selected = slint::BackendSelector::new()
            .with_winit_window_attributes_hook(|attributes| {
                attributes.with_name(infrastructure::paths::APP_ID, infrastructure::paths::APP_ID)
            })
            .select();
        if let Err(error) = selected {
            tracing::warn!(%error, "failed to configure the winit backend");
        }
    }
}

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some(STATUS_LINE_FLAG) {
        if let Some(url) = args.get(1) {
            infrastructure::claude::forward_status_line(url, std::io::stdin().lock());
        }
        return Ok(());
    }
    select_backend();
    // ssh runs the app as its askpass program with the question as the only
    // argument.
    if let (Ok(host), [prompt]) = (std::env::var(askpass::HOST_VARIABLE), args.as_slice()) {
        std::process::exit(askpass::run(&host, prompt));
    }
    if args.first().map(String::as_str) == Some(infrastructure::updates::INSTALL_UPDATE_ARG) {
        let package = args.get(1).context("missing update package path")?;
        return updater::run(package.into());
    }

    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_env("REPOHIVE_LOG").unwrap_or_else(|_| EnvFilter::new("warn")),
        )
        .with_writer(std::io::stderr)
        .init();

    terminal::font::preload();
    let paths = AppPaths::standard().context("the configuration folder of the user is unknown")?;
    let (config, warning) = store::load_config(&paths.config_file());
    let warning = warning.map(|detail| {
        format!("The configuration could not be read and defaults are used: {detail}")
    });

    let app = app::App::start(paths, config, warning)?;
    // A folder given on the command line opens directly; otherwise the list
    // of workspaces is shown.
    let folder = args
        .iter()
        .find(|arg| !arg.starts_with("--"))
        .map(PathBuf::from);
    match folder {
        Some(folder) => {
            if let Err(error) = app.open_workspace(&folder) {
                app.show_home();
                eprintln!("{error}");
            }
        }
        None => app.show_home(),
    }
    slint::run_event_loop()?;
    app.shutdown();
    Ok(())
}
