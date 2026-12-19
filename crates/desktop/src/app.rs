//! The application: configuration, the home window and the open workspaces.
//! All state lives on the UI thread; background threads hand their results
//! over with `slint::invoke_from_event_loop`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use domain::session::Status;
use domain::workspace::{COLORS, color_of, folder_name, initials, plain_path, workspace_id};
use infrastructure::claude::{self, HookEvent, HookServer, StatusReport, TranscriptIndex};
use infrastructure::paths::AppPaths;
use infrastructure::store::{self, Config, KnownWorkspace, SessionStore};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

use crate::workspace::Workspace;
use crate::{HomeWindow, Texts, WorkspaceCard, util};

thread_local! {
    static APP: RefCell<Option<Rc<App>>> = const { RefCell::new(None) };
}

/// Runs a closure with the application on the UI thread; callable from any
/// thread.
pub fn post(action: impl FnOnce(&Rc<App>) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(app) = APP.with(|app| app.borrow().clone()) {
            action(&app);
        }
    });
}

pub struct App {
    pub paths: AppPaths,
    pub config: RefCell<Config>,
    pub hooks: HookServer,
    pub transcripts: Arc<TranscriptIndex>,
    pub claude_config: PathBuf,
    pub(crate) home: RefCell<Option<HomeWindow>>,
    pub workspaces: RefCell<HashMap<String, Rc<Workspace>>>,
    clipboard: RefCell<Option<arboard::Clipboard>>,
    timers: RefCell<Vec<slint::Timer>>,
    pub updates: crate::updates_ui::UpdateState,
    pub remotes: RefCell<crate::remote::Remotes>,
    /// The keyboard shortcuts, from `config.shortcuts`.
    pub keymap: RefCell<crate::keymap::Keymap>,
}

impl App {
    pub fn start(
        paths: AppPaths,
        config: Config,
        warning: Option<String>,
    ) -> anyhow::Result<Rc<Self>> {
        let hooks = HookServer::start(
            Arc::new(|event: HookEvent| post(move |app| app.on_hook(event))),
            Arc::new(|report: StatusReport| post(move |app| app.on_status(report))),
        )?;
        let keymap = crate::keymap::Keymap::new(&config.shortcuts);
        let app = Rc::new(Self {
            paths,
            keymap: RefCell::new(keymap),
            config: RefCell::new(config),
            hooks,
            transcripts: Arc::new(TranscriptIndex::new()),
            claude_config: claude::config_dir(),
            home: RefCell::new(None),
            remotes: RefCell::new(Default::default()),
            workspaces: RefCell::new(HashMap::new()),
            clipboard: RefCell::new(None),
            timers: RefCell::new(Vec::new()),
            updates: Default::default(),
        });
        APP.with(|slot| *slot.borrow_mut() = Some(app.clone()));

        let frame_timer = slint::Timer::default();
        frame_timer.start(
            slint::TimerMode::Repeated,
            Duration::from_millis(16),
            || {
                if let Some(app) = APP.with(|app| app.borrow().clone()) {
                    let workspaces: Vec<Rc<Workspace>> =
                        app.workspaces.borrow().values().cloned().collect();
                    for workspace in workspaces {
                        workspace.tick();
                    }
                }
            },
        );
        let slow_timer = slint::Timer::default();
        slow_timer.start(slint::TimerMode::Repeated, Duration::from_secs(1), || {
            if let Some(app) = APP.with(|app| app.borrow().clone()) {
                let workspaces: Vec<Rc<Workspace>> =
                    app.workspaces.borrow().values().cloned().collect();
                for workspace in workspaces {
                    workspace.slow_tick();
                }
            }
        });
        app.timers.borrow_mut().extend([frame_timer, slow_timer]);
        crate::updates_ui::start(&app);

        if let Some(warning) = warning {
            app.show_home();
            if let Some(home) = app.home.borrow().as_ref() {
                home.set_message(warning.into());
            }
        }
        Ok(app)
    }

    pub fn shutdown(&self) {
        let workspaces: Vec<Rc<Workspace>> = self
            .workspaces
            .borrow_mut()
            .drain()
            .map(|(_, ws)| ws)
            .collect();
        for workspace in workspaces {
            workspace.kill_all();
        }
        self.hooks.close();
        APP.with(|slot| slot.borrow_mut().take());
    }

    pub fn config(&self) -> Config {
        self.config.borrow().clone()
    }

    /// Saves the configuration; failures are shown in every open window.
    pub fn save_config(&self) {
        let config = self.config();
        if let Err(error) = store::save_config(&self.paths.config_file(), &config) {
            let detail = error.to_string();
            for workspace in self.workspaces.borrow().values() {
                workspace.show_error("save-failed", &detail);
            }
        }
    }

    /// Selects the language of the user interface. Slint knows the bundled
    /// translations only once a window exists, so this runs after windows
    /// are created too.
    pub fn apply_language(&self) {
        let language = self.config.borrow().language.clone();
        let chosen = if language.is_empty() {
            util::system_language()
        } else {
            language
        };
        let _ = slint::select_bundled_translation(if chosen == "cs" { "cs" } else { "" });
    }

    pub fn font_base(&self) -> f32 {
        self.config.borrow().font_size as f32
    }

    pub fn with_clipboard<T>(
        &self,
        action: impl FnOnce(&mut arboard::Clipboard) -> T,
    ) -> Result<T, String> {
        let mut slot = self.clipboard.borrow_mut();
        if slot.is_none() {
            *slot = Some(arboard::Clipboard::new().map_err(|error| error.to_string())?);
        }
        Ok(action(slot.as_mut().expect("clipboard")))
    }

    /// Opens a workspace in its own window, or brings its window forward.
    pub fn open_workspace(self: &Rc<Self>, path: &Path) -> Result<(), String> {
        let resolved =
            std::fs::canonicalize(path).map_err(|error| format!("{}: {error}", path.display()))?;
        // On Windows `canonicalize` gives `\\?\D:\…`; programs started in
        // such a folder (Claude Code, the shell) land in C:\Windows.
        let resolved = PathBuf::from(plain_path(&resolved.to_string_lossy()));
        if !resolved.is_dir() {
            return Err(format!("{}: not a folder", resolved.display()));
        }
        let path_text = resolved.to_string_lossy().into_owned();
        let id = workspace_id(&path_text);
        if let Some(existing) = self.workspaces.borrow().get(&id).cloned() {
            existing.bring_forward();
            self.hide_home();
            return Ok(());
        }
        {
            let mut config = self.config.borrow_mut();
            let now = chrono::Utc::now().timestamp_millis();
            match config
                .workspaces
                .iter_mut()
                .find(|known| known.path == path_text)
            {
                Some(known) => known.last_opened_ms = now,
                None => config.workspaces.push(KnownWorkspace {
                    path: path_text.clone(),
                    color: None,
                    last_opened_ms: now,
                    window: None,
                }),
            }
        }
        self.save_config();
        let workspace =
            Workspace::open(self, id.clone(), resolved).map_err(|error| error.to_string())?;
        self.apply_language();
        workspace.refresh_sessions();
        crate::updates_ui::show_state(self, workspace.window());
        self.workspaces.borrow_mut().insert(id, workspace.clone());
        workspace.show();
        self.hide_home();
        self.refresh_home();
        Ok(())
    }

    /// Called when a workspace window closed.
    pub fn workspace_closed(&self, id: &str) {
        let removed = self.workspaces.borrow_mut().remove(id);
        if let Some(workspace) = removed {
            workspace.kill_all();
        }
        self.refresh_home();
        self.update_badge();
    }

    /// The number of sessions that wait for the user (a question, a
    /// permission, or work finished while they looked elsewhere) on the
    /// application icon.
    pub fn update_badge(&self) {
        let workspaces: Vec<Rc<Workspace>> = self.workspaces.borrow().values().cloned().collect();
        let count = workspaces
            .iter()
            .flat_map(|workspace| workspace.statuses())
            .filter(|status| matches!(status, Status::NeedsInput | Status::DoneInBackground))
            .count() as u32;
        let mut windows: Vec<&slint::Window> = workspaces
            .iter()
            .map(|workspace| workspace.window().window())
            .collect();
        let home = self.home.borrow();
        if let Some(home) = home.as_ref() {
            windows.push(home.window());
        }
        if count == 0 {
            for window in &windows {
                crate::attention::request_attention(window, false);
            }
        }
        crate::attention::set_badge(count, &windows);
    }

    pub fn show_home(self: &Rc<Self>) {
        if self.home.borrow().is_none() {
            match HomeWindow::new() {
                Ok(home) => {
                    self.wire_home(&home);
                    *self.home.borrow_mut() = Some(home);
                    self.apply_language();
                }
                Err(error) => {
                    tracing::error!("home window: {error}");
                    return;
                }
            }
        }
        self.refresh_home();
        if let Some(home) = self.home.borrow().as_ref() {
            let _ = home.show();
            util::bring_forward(home.window());
        }
    }

    pub(crate) fn hide_home(&self) {
        if let Some(home) = self.home.borrow().as_ref() {
            let _ = home.hide();
        }
    }

    fn wire_home(self: &Rc<Self>, home: &HomeWindow) {
        let weak_app = Rc::downgrade(self);
        home.set_colors(ModelRc::new(VecModel::from(
            COLORS
                .iter()
                .map(|color| util::parse_color(color))
                .collect::<Vec<_>>(),
        )));
        home.on_remote_open_dialog({
            let weak_app = weak_app.clone();
            move || {
                if let Some(app) = weak_app.upgrade() {
                    app.browse_start();
                }
            }
        });
        home.on_remote_connect({
            let weak_app = weak_app.clone();
            move |host| {
                if let Some(app) = weak_app.upgrade() {
                    app.browse_connect(host.to_string());
                }
            }
        });
        home.on_remote_list({
            let weak_app = weak_app.clone();
            move |path| {
                if let Some(app) = weak_app.upgrade() {
                    app.browse_list(path.to_string());
                }
            }
        });
        home.on_remote_open({
            let weak_app = weak_app.clone();
            move |path| {
                let Some(app) = weak_app.upgrade() else {
                    return;
                };
                let host = app
                    .home
                    .borrow()
                    .as_ref()
                    .map(|home| home.get_remote_host().to_string())
                    .unwrap_or_default();
                if let Some(home) = app.home.borrow().as_ref() {
                    home.set_remote_visible(false);
                }
                app.open_remote(&host, &path);
            }
        });
        home.on_choose_folder({
            let weak_app = weak_app.clone();
            move || {
                let Some(app) = weak_app.upgrade() else {
                    return;
                };
                let dialog = rfd::FileDialog::new().set_title("RepoHive");
                if let Some(folder) = dialog.pick_folder()
                    && let Err(error) = app.open_workspace(&folder)
                {
                    app.home_error("open-failed", &error);
                }
            }
        });
        home.on_open_workspace({
            let weak_app = weak_app.clone();
            move |id| {
                let Some(app) = weak_app.upgrade() else {
                    return;
                };
                let path = app
                    .config
                    .borrow()
                    .workspaces
                    .iter()
                    .find(|known| workspace_id(&known.path) == id.as_str())
                    .map(|known| known.path.clone());
                if let Some((host, remote_path)) =
                    path.as_deref().and_then(crate::remote::parse_remote_uri)
                {
                    if let Some(existing) = app.workspaces.borrow().get(id.as_str()).cloned() {
                        existing.bring_forward();
                        return;
                    }
                    app.open_remote(&host, &remote_path);
                    return;
                }
                let path = path.map(PathBuf::from);
                if let Some(path) = path
                    && let Err(error) = app.open_workspace(&path)
                {
                    app.home_error("open-failed", &error);
                }
            }
        });
        home.on_forget_workspace({
            let weak_app = weak_app.clone();
            move |id| {
                let Some(app) = weak_app.upgrade() else {
                    return;
                };
                if app.workspaces.borrow().contains_key(id.as_str()) {
                    app.home_error("workspace-open", "");
                    return;
                }
                app.config
                    .borrow_mut()
                    .workspaces
                    .retain(|known| workspace_id(&known.path) != id.as_str());
                app.save_config();
                app.refresh_home();
            }
        });
        home.on_set_color({
            let weak_app = weak_app.clone();
            move |id, index| {
                if let Some(app) = weak_app.upgrade() {
                    app.set_workspace_color(&id, index.max(0) as usize);
                }
            }
        });
        home.on_open_settings({
            let weak_app = weak_app.clone();
            move || {
                if let Some(app) = weak_app.upgrade()
                    && let Some(home) = app.home.borrow().as_ref()
                {
                    home.set_settings_visible(true);
                }
                if let Some(app) = weak_app.upgrade() {
                    crate::settings_page::open(&app, &crate::settings_page::Page::Home);
                }
            }
        });
        let close_settings = {
            let weak_app = weak_app.clone();
            move || {
                if let Some(app) = weak_app.upgrade()
                    && let Some(home) = app.home.borrow().as_ref()
                {
                    home.set_settings_visible(false);
                }
            }
        };
        let close_by_key = close_settings.clone();
        let keys_app = weak_app.clone();
        crate::settings_page::wire(
            &home.global::<crate::SettingsState>(),
            weak_app.clone(),
            crate::settings_page::Page::Home,
            crate::settings_page::Hooks {
                close: Box::new(close_settings),
                shortcut: Box::new(move |text, modifiers| {
                    let action = keys_app
                        .upgrade()
                        .and_then(|app| app.keymap.borrow().of_event(text, modifiers));
                    let settings = action == Some(crate::keymap::Action::Settings);
                    if settings {
                        close_by_key();
                    }
                    settings
                }),
                set_color: Box::new(|_| {}),
                stop_agent: Box::new(|| {}),
            },
        );
        home.window().on_close_requested({
            let weak_app = weak_app.clone();
            move || {
                if let Some(app) = weak_app.upgrade() {
                    app.home.borrow_mut().take();
                }
                slint::CloseRequestResponse::HideWindow
            }
        });
    }

    /// Progress of connecting to a server, as `stage:host`; empty hides it.
    pub(crate) fn set_home_status(&self, status: &str) {
        if let Some(home) = self.home.borrow().as_ref() {
            let (code, host) = status.split_once(':').unwrap_or(("", ""));
            let text = home
                .global::<Texts>()
                .invoke_remote_status(code.into(), host.into());
            home.set_status(text);
            if !status.is_empty() {
                home.set_message(SharedString::new());
            }
        }
    }

    pub(crate) fn home_error(&self, code: &str, detail: &str) {
        self.set_home_status("");
        if let Some(home) = self.home.borrow().as_ref() {
            let text = home
                .global::<Texts>()
                .invoke_error(code.into(), detail.into());
            home.set_message(text);
        }
    }

    pub fn refresh_home(&self) {
        let home = self.home.borrow();
        let Some(home) = home.as_ref() else { return };
        home.set_font_base(self.font_base());
        home.set_update_available(crate::updates_ui::is_available(self));
        home.global::<crate::Theme>()
            .set_chosen_accent(util::accent_color(&self.config.borrow().accent));
        let config = self.config();
        let mut known = config.workspaces.clone();
        known.sort_by_key(|known| std::cmp::Reverse(known.last_opened_ms));
        let workspaces = self.workspaces.borrow();
        let now_ms = domain::tracker::millis(std::time::SystemTime::now());
        home.set_version(util::CURRENT_VERSION.into());
        let cards: Vec<WorkspaceCard> = known
            .iter()
            .map(|known| {
                let id = workspace_id(&known.path);
                let name = folder_name(&known.path);
                let mut card = WorkspaceCard {
                    id: id.clone().into(),
                    name: name.clone().into(),
                    path: known.path.clone().into(),
                    tint: util::parse_color(color_of(&known.path, known.color.as_deref())),
                    initials: initials(&name).into(),
                    last_opened: util::format_time_ms(known.last_opened_ms)
                        .split(' ')
                        .next()
                        .unwrap_or_default()
                        .into(),
                    opened_minutes: if known.last_opened_ms > 0 {
                        ((now_ms - known.last_opened_ms).max(0) / 60_000) as i32
                    } else {
                        -1
                    },
                    ..Default::default()
                };
                if let Some((host, path)) = crate::remote::parse_remote_uri(&known.path) {
                    card.host = host.into();
                    card.remote_path = path.into();
                }
                if let Some(workspace) = workspaces.get(&id) {
                    card.open = true;
                    for status in workspace.statuses() {
                        card.session_count += 1;
                        match status {
                            Status::Working => card.working += 1,
                            Status::NeedsInput => card.waiting += 1,
                            Status::DoneInBackground => card.done += 1,
                            _ => {}
                        }
                    }
                } else {
                    let remote = crate::remote::parse_remote_uri(&known.path).is_some();
                    card.missing = !remote && !Path::new(&known.path).is_dir();
                    // The tree of a remote workspace is on its server: unknown
                    // until it is opened.
                    card.session_count = if remote {
                        -1
                    } else {
                        SessionStore::open(&self.paths.workspace_dir(&id))
                            .tree()
                            .len() as i32
                    };
                }
                card
            })
            .collect();
        home.set_workspaces(ModelRc::new(VecModel::from(cards)));
    }

    /// A workspace whose tree holds a session key.
    pub fn workspace_of(&self, key: &str) -> Option<Rc<Workspace>> {
        self.workspaces
            .borrow()
            .values()
            .find(|workspace| workspace.has_session(key))
            .cloned()
    }

    fn on_hook(&self, event: HookEvent) {
        if let Some(workspace) = self.workspace_of(&event.key) {
            workspace.on_hook(event);
            self.refresh_home();
        }
    }

    fn on_status(&self, report: StatusReport) {
        if let Some(workspace) = self.workspace_of(&report.key) {
            workspace.on_status(report);
        }
    }

    /// Applies changed settings to every window.
    pub fn settings_changed(self: &Rc<Self>) {
        self.settings_changed_from(None);
    }

    /// Applies changed settings; the settings page `origin` keeps the
    /// values in its fields, as the user may still be typing there.
    pub fn settings_changed_from(self: &Rc<Self>, origin: Option<&crate::settings_page::Page>) {
        *self.keymap.borrow_mut() = crate::keymap::Keymap::new(&self.config.borrow().shortcuts);
        self.apply_language();
        let workspaces: Vec<Rc<Workspace>> = self.workspaces.borrow().values().cloned().collect();
        for workspace in workspaces {
            workspace.apply_appearance();
            workspace.request_refresh();
        }
        self.refresh_home();
        crate::updates_ui::settings_changed(self);
        crate::settings_page::refresh_all(self, origin);
    }

    /// Settings › Updates in a workspace window, or on the start screen
    /// when no workspace is open.
    pub fn show_updates(self: &Rc<Self>) {
        let workspace = self.workspaces.borrow().values().next().cloned();
        match workspace {
            Some(workspace) => workspace.show_updates(),
            None => {
                self.show_home();
                if let Some(home) = self.home.borrow().as_ref() {
                    home.set_settings_visible(true);
                }
                crate::settings_page::open_at(self, &crate::settings_page::Page::Home, "updates");
            }
        }
    }

    /// Gives a workspace one of the colors of `COLORS`.
    pub fn set_workspace_color(self: &Rc<Self>, id: &str, index: usize) {
        let Some(color) = COLORS.get(index) else {
            return;
        };
        for known in self.config.borrow_mut().workspaces.iter_mut() {
            if workspace_id(&known.path) == id {
                known.color = Some(color.to_string());
            }
        }
        self.save_config();
        self.refresh_home();
        let workspace = self.workspaces.borrow().get(id).cloned();
        if let Some(workspace) = workspace {
            workspace.apply_appearance();
        }
        crate::settings_page::refresh_all(self, None);
    }

    /// The color of a workspace path.
    pub fn color_of(&self, path: &str) -> slint::Color {
        let config = self.config.borrow();
        util::parse_color(color_of(
            path,
            config.known(path).and_then(|known| known.color.as_deref()),
        ))
    }

    pub fn root_label(window: &crate::WorkspaceWindow) -> SharedString {
        window.global::<Texts>().invoke_root_repo()
    }
}

/// Updates a model in place: unchanged rows are left alone and rows are
/// added or removed at the end, so that a refresh neither resets scroll
/// positions nor makes the list flicker.
pub fn set_vec_model<T: Clone + PartialEq + 'static>(
    current: ModelRc<T>,
    rows: Vec<T>,
    set: impl FnOnce(ModelRc<T>),
) {
    let Some(model) = current.as_any().downcast_ref::<VecModel<T>>() else {
        set(ModelRc::new(VecModel::from(rows)));
        return;
    };
    let old = model.row_count();
    for (index, row) in rows.iter().enumerate().take(old) {
        if model.row_data(index).as_ref() != Some(row) {
            model.set_row_data(index, row.clone());
        }
    }
    if rows.len() > old {
        for row in rows.into_iter().skip(old) {
            model.push(row);
        }
    } else {
        for index in (rows.len()..old).rev() {
            model.remove(index);
        }
    }
}
