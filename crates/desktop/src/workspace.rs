//! One open workspace: its window, session tree, terminals and git overview.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use domain::git::ChangeStatus;
use domain::git::graph::{Anchor, GraphRow};
use domain::session::{DEFAULT_NAME, Session, Status, short_id, truncate};
use domain::tracker::{HookKind, Tracker};
use domain::workspace::{folder_name, initials};
use infrastructure::claude::{self, HookEvent, StatusReport};
use infrastructure::git::{self, CommitLog, CommitPlace, DiffNote, DiffResult};
use infrastructure::paths::{AppPaths, write_atomic};
use infrastructure::pty::StartSpec;
use infrastructure::store::{self, SessionStore};
use infrastructure::terminal::{Terminal, TerminalListener};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

use crate::app::{App, post, set_vec_model};
use crate::host::{Host, Link, RemoteWorkspace};
use crate::keymap;
use crate::overview::{self, Overview, OverviewRequest, RowFilter};
use crate::settings_page;
use crate::terminal::input::{Modifiers, MouseButton, MouseKind};
use crate::terminal::{Request, TerminalView};
use crate::{
    CommitRow, DiffRow, GraphSegment, HiddenItem, RepoChoice, SessionHeader, SessionItem,
    SwitchItem, Texts, WorkspaceWindow, plan, util,
};
use infrastructure::remote::client::RemoteClient;
use infrastructure::store::Persist;
use protocol::{Event, Request as ProtocolRequest, StartSession, WorkspaceInfo};

/// Claude Code may write the title shortly after it finishes a turn.
const LATE_TITLE_DELAY: Duration = Duration::from_secs(3);
/// The git overview refreshes this often while it is visible.
const AUTO_REFRESH: Duration = Duration::from_secs(10);
/// Edits reported by hooks refresh the overview after this pause.
const EDIT_REFRESH_DELAY: Duration = Duration::from_millis(1500);

const LANE_COLORS: [&str; 8] = [
    "#4c8dff", "#3fb86b", "#e0a63a", "#c678dd", "#3cbcc4", "#e5534b", "#b8d45a", "#f08ab4",
];

/// Collects terminal events from reader threads.
struct Listener {
    workspace_id: String,
    outputs: Arc<Mutex<HashSet<String>>>,
}

impl TerminalListener for Listener {
    fn output(&self, key: &str) {
        self.outputs
            .lock()
            .expect("outputs poisoned")
            .insert(key.to_owned());
    }

    fn exited(&self, key: &str, exit_code: i32) {
        let (id, key) = (self.workspace_id.clone(), key.to_owned());
        post(move |app| {
            if let Some(workspace) = app.workspaces.borrow().get(&id).cloned() {
                workspace.on_exit(&key, exit_code);
            }
        });
    }

    fn clipboard_store(&self, _key: &str, text: String) {
        post(move |app| {
            let _ = app.with_clipboard(|clipboard| clipboard.set_text(text));
        });
    }
}

/// Which terminal of the window: the Claude Code session or the shell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pane {
    Claude,
    Shell,
}

/// One of the workspace's shells, a tab of the panel.
struct ShellTab {
    number: u32,
    terminal: Option<Arc<Terminal>>,
    /// How the shell ended; `None` while it runs or before it started.
    exit: Option<i32>,
}

/// The workspace's shells.
#[derive(Default)]
struct ShellState {
    tabs: Vec<ShellTab>,
    active: usize,
    /// The number of the next new shell.
    next: u32,
    focused: bool,
}

#[derive(Default)]
struct GitState {
    overview: Option<Arc<Overview>>,
    busy: bool,
    /// Another refresh was asked for while one ran.
    again: bool,
    last_refresh: Option<Instant>,
    refresh_at: Option<Instant>,
    /// Filter of the git page: index into the session tree + 1; 0 = all.
    filter: usize,
    only_changed: bool,
    selected: Option<(usize, usize)>,
    side_selected: Option<(usize, usize)>,
    commit_repo: Option<PathBuf>,
    commit_repos: Vec<PathBuf>,
    /// The repository whose commits are shown and a fingerprint of them, so
    /// that a refresh that finds the same history changes nothing.
    commits_shown: Option<((PathBuf, Option<String>), String)>,
    /// The branch viewed in the commits tab per repository; none is HEAD.
    branch_by_repo: HashMap<PathBuf, String>,
    /// Branch of each entry of the branch selector (`None` for HEAD).
    commit_branches: Vec<Option<String>>,
    /// Search text of the repository picker.
    commit_search: String,
    /// Search words of the git page, lower case.
    git_search: Vec<String>,
    /// The repository chosen in the commits tab, per session.
    commit_repo_by_session: HashMap<String, PathBuf>,
    /// Repositories expanded on the git page.
    expanded: HashSet<PathBuf>,
    /// Repositories and folders collapsed in the session's change tree.
    side_collapsed: HashSet<String>,
}

pub struct Workspace {
    app: Weak<App>,
    pub id: String,
    path: PathBuf,
    path_text: String,
    data_dir: PathBuf,
    project_dir: PathBuf,
    sessions: SessionStore,
    window: WorkspaceWindow,
    view: RefCell<TerminalView>,
    shell_view: RefCell<TerminalView>,
    shell: RefCell<ShellState>,
    /// Shells of a remote workspace that ran at the agent when it opened,
    /// shown when the panel opens.
    remote_shells: RefCell<Vec<u32>>,
    terminals: RefCell<HashMap<String, Arc<Terminal>>>,
    tracker: RefCell<Tracker>,
    host: Host,
    /// The conversations listed in the hidden sessions dialog.
    transcripts: RefCell<Vec<claude::TranscriptSummary>>,
    active: RefCell<Option<String>>,
    outputs: Arc<Mutex<HashSet<String>>>,
    git: RefCell<GitState>,
    start_error: RefCell<Option<(String, String)>>,
    hidden_all: RefCell<Vec<HiddenItem>>,
    closed: Cell<bool>,
    /// Ctrl+wheel distance not yet turned into a font size step.
    zoom_rest: Cell<f32>,
    /// The minute the times in the session tree were computed for.
    shown_minute: Cell<i64>,
    timers: RefCell<Vec<slint::Timer>>,
    /// Plans of the conversations shown in this window, by Claude ID.
    plans: RefCell<HashMap<String, PlanEntry>>,
    /// The conversation whose plan the window shows.
    plan_shown: RefCell<String>,
    /// Pasted files are being copied or sent.
    pasting: Cell<bool>,
}

/// What the window knows of a conversation's plan.
#[derive(Default)]
struct PlanEntry {
    plan: Option<claude::Plan>,
    /// The text before the last update, while that update's changes are
    /// marked.
    previous: Option<String>,
    updated: Option<chrono::DateTime<chrono::Local>>,
    /// The last update replaced the plan with a new one (a new plan mode in
    /// the same conversation writes the same file): nothing is marked.
    fresh: bool,
    /// Changed since the plan panel last showed it.
    unseen: bool,
}

impl Workspace {
    pub fn open(app: &Rc<App>, id: String, path: PathBuf) -> anyhow::Result<Rc<Self>> {
        let data_dir = app.paths.workspace_dir(&id);
        let project_dir = claude::project_dir(&app.claude_config, &path);
        let host = Host::Local {
            transcripts: app.transcripts.clone(),
            project_dir: project_dir.clone(),
        };
        let path_text = path.to_string_lossy().into_owned();
        Self::create(
            app,
            id,
            path,
            path_text,
            host,
            SessionStore::open(&data_dir),
            project_dir,
        )
    }

    fn create(
        app: &Rc<App>,
        id: String,
        path: PathBuf,
        path_text: String,
        host: Host,
        sessions: SessionStore,
        project_dir: PathBuf,
    ) -> anyhow::Result<Rc<Self>> {
        let data_dir = app.paths.workspace_dir(&id);
        let config = app.config();
        let window = WorkspaceWindow::new()?;
        let workspace = Rc::new(Self {
            app: Rc::downgrade(app),
            project_dir,
            sessions,
            view: RefCell::new(TerminalView::new(
                &config.terminal_font,
                config.terminal_font_size as f32,
            )),
            shell_view: RefCell::new(TerminalView::new(
                &config.terminal_font,
                config.terminal_font_size as f32,
            )),
            shell: RefCell::new(ShellState::default()),
            remote_shells: RefCell::new(Vec::new()),
            terminals: RefCell::new(HashMap::new()),
            tracker: RefCell::new(Tracker::default()),
            host,
            transcripts: RefCell::new(Vec::new()),
            active: RefCell::new(None),
            outputs: Arc::new(Mutex::new(HashSet::new())),
            git: RefCell::new(GitState {
                only_changed: true,
                ..Default::default()
            }),
            start_error: RefCell::new(None),
            hidden_all: RefCell::new(Vec::new()),
            closed: Cell::new(false),
            zoom_rest: Cell::new(0.0),
            shown_minute: Cell::new(0),
            timers: RefCell::new(Vec::new()),
            plans: RefCell::new(HashMap::new()),
            plan_shown: RefCell::new(String::new()),
            pasting: Cell::new(false),
            id,
            path,
            path_text,
            data_dir,
            window,
        });
        workspace.wire();
        workspace.apply_appearance();
        workspace.refresh_sessions();
        workspace.request_refresh();
        Ok(workspace)
    }

    fn app(&self) -> Option<Rc<App>> {
        self.app.upgrade()
    }

    pub fn window(&self) -> &WorkspaceWindow {
        &self.window
    }

    pub fn show(&self) {
        let saved = self
            .app()
            .and_then(|app| app.config().known(&self.path_text)?.window);
        if let Some(size) = saved {
            self.window
                .window()
                .set_size(slint::LogicalSize::new(size.width, size.height));
        }
        let _ = self.window.show();
        if saved.is_some_and(|size| size.maximized) {
            self.window.window().set_maximized(true);
        }
        util::bring_forward(self.window.window());
        self.window.invoke_focus_tree();
    }

    /// Keeps the window size for the next time the workspace opens.
    fn remember_window(&self) {
        let Some(app) = self.app() else { return };
        let window = self.window.window();
        let maximized = window.is_maximized();
        let size = window.size().to_logical(window.scale_factor());
        {
            let mut config = app.config.borrow_mut();
            let Some(known) = config
                .workspaces
                .iter_mut()
                .find(|known| known.path == self.path_text)
            else {
                return;
            };
            let (width, height) = match (maximized, known.window) {
                // A maximized window remembers the size it had before.
                (true, Some(previous)) => (previous.width, previous.height),
                _ => (size.width, size.height),
            };
            if width < 200.0 || height < 200.0 {
                return;
            }
            known.window = Some(store::WindowSize {
                width,
                height,
                maximized,
            });
        }
        app.save_config();
    }

    pub fn bring_forward(&self) {
        let _ = self.window.show();
        util::bring_forward(self.window.window());
    }

    pub fn has_session(&self, key: &str) -> bool {
        self.sessions.find(key).is_some()
    }

    pub fn statuses(&self) -> Vec<Status> {
        let tracker = self.tracker.borrow();
        self.sessions
            .tree()
            .iter()
            .map(|item| tracker.state(&item.key).shown_status())
            .collect()
    }

    /// Changes the terminal font size by `delta` points (0: the default) in
    /// every window, and remembers it.
    fn zoom(&self, delta: i32) {
        let Some(app) = self.app() else { return };
        {
            let mut config = app.config.borrow_mut();
            let size = if delta == 0 {
                store::Config::default().terminal_font_size
            } else {
                config.terminal_font_size.saturating_add_signed(delta)
            };
            let size = size.clamp(store::MIN_FONT_SIZE, store::MAX_FONT_SIZE);
            if size == config.terminal_font_size {
                return;
            }
            config.terminal_font_size = size;
        }
        app.save_config();
        app.settings_changed();
    }

    /// Ctrl+wheel: one point per wheel step.
    fn zoom_wheel(&self, delta_y: f32) {
        let steps = {
            let mut rest = self.zoom_rest.get() + delta_y;
            let step = 40.0;
            let steps = (rest / step).trunc();
            rest -= steps * step;
            self.zoom_rest.set(rest);
            steps as i32
        };
        if steps != 0 {
            self.zoom(steps.signum());
        }
    }

    /// Local sessions that work or wait for the user in the middle of a
    /// turn; closing the window would interrupt them. Remote ones go on.
    fn busy_count(&self) -> usize {
        if self.host.remote().is_some() {
            return 0;
        }
        self.statuses()
            .into_iter()
            .filter(|status| matches!(status, Status::Working | Status::NeedsInput))
            .count()
    }

    fn close_now(&self) {
        if let Some(app) = self.app() {
            settings_page::flush(&app);
        }
        self.remember_window();
        self.kill_all();
        if let Some(app) = self.app() {
            app.workspace_closed(&self.id);
        }
    }

    /// The window closes: local sessions end; remote ones keep running on
    /// their computer and are only no longer mirrored.
    pub fn kill_all(&self) {
        self.closed.set(true);
        let shell: Vec<Arc<Terminal>> = self
            .shell
            .borrow_mut()
            .tabs
            .iter_mut()
            .filter_map(|tab| tab.terminal.take())
            .collect();
        match self.host.remote() {
            Some(remote) => {
                if let Some(client) = remote.client() {
                    for terminal in self.terminals.borrow().values().chain(shell.iter()) {
                        client.detach(terminal);
                    }
                }
            }
            None => {
                for terminal in self.terminals.borrow().values().chain(shell.iter()) {
                    terminal.kill();
                }
            }
        }
        self.timers.borrow_mut().clear();
    }

    pub fn show_error(&self, code: &str, detail: &str) {
        let text = self
            .window
            .global::<Texts>()
            .invoke_error(code.into(), detail.into());
        self.window.set_message(text);
    }

    pub fn apply_appearance(&self) {
        let Some(app) = self.app() else { return };
        let config = app.config();
        let name = folder_name(&self.path_text);
        self.window.set_workspace_name(name.clone().into());
        self.window
            .set_workspace_path(self.path_text.clone().into());
        self.window.set_initials(initials(&name).into());
        self.window.set_tint(app.color_of(&self.path_text));
        self.window.set_font_base(config.font_size as f32);
        let shell_key = app
            .keymap
            .borrow()
            .keys(keymap::Action::Shell)
            .first()
            .map(|key| keymap::pretty(key))
            .unwrap_or_default();
        self.window.set_shell_shortcut(shell_key.into());
        let hints: Vec<crate::ShortcutHint> = {
            use keymap::Action;
            let keymap = app.keymap.borrow();
            [
                Action::NewSession,
                Action::Switcher,
                Action::Git,
                Action::Shell,
                Action::Settings,
            ]
            .into_iter()
            .filter_map(|action| {
                let key = keymap.keys(action).first()?;
                Some(crate::ShortcutHint {
                    id: keymap::info(action).id.into(),
                    caps: ModelRc::new(VecModel::from(
                        keymap::caps(key)
                            .into_iter()
                            .map(SharedString::from)
                            .collect::<Vec<_>>(),
                    )),
                })
            })
            .collect()
        };
        self.window
            .set_hint_keys(ModelRc::new(VecModel::from(hints)));
        self.window
            .global::<crate::Theme>()
            .set_mono_font(util::mono_font().into());
        self.window
            .global::<crate::Theme>()
            .set_chosen_accent(util::accent_color(&config.accent));
        self.window.set_side_width(config.side_panel_width);
        self.window.set_plan_width(config.plan_panel_width);
        // The plan's headings take the accent.
        let shown = self.plan_shown.borrow().clone();
        if !shown.is_empty() {
            self.render_plan(&shown);
        }
        self.window.set_shell_height(config.shell_panel_height);
        let label = match self.host.remote() {
            Some(remote) => format!("{}:{}", remote.host, self.path.display()),
            None => self.path_text.clone(),
        };
        self.window.set_shell_label(label.into());
        self.window.set_local_files(self.host.remote().is_none());
        for view in [&self.view, &self.shell_view] {
            let mut view = view.borrow_mut();
            view.set_font(&config.terminal_font, config.terminal_font_size as f32);
            view.scroll_speed = config.scroll_speed;
        }
    }

    fn display_name(&self, item: &Session) -> SharedString {
        if item.name == DEFAULT_NAME {
            self.window.global::<Texts>().invoke_default_session_name()
        } else {
            item.name.clone().into()
        }
    }

    fn names(&self) -> HashMap<String, String> {
        self.sessions
            .tree()
            .iter()
            .map(|item| (item.key.clone(), self.display_name(item).to_string()))
            .collect()
    }

    /// Updates the tree, the header and the filters.
    pub fn refresh_sessions(&self) {
        let tree = self.sessions.tree();
        let active = self.active.borrow().clone();
        let tracker = self.tracker.borrow();
        let now = domain::tracker::millis(SystemTime::now());
        self.shown_minute.set(now / 60_000);
        let items: Vec<SessionItem> = tree
            .iter()
            .map(|item| {
                let session = tracker.state(&item.key);
                let state = session.shown_status();
                let minutes = minutes_in(&session, now);
                SessionItem {
                    key: item.key.clone().into(),
                    name: self.display_name(item),
                    status: state.code().into(),
                    exit_code: exit_code(state),
                    active: active.as_deref() == Some(item.key.as_str()),
                    minutes,
                }
            })
            .collect();
        let active_index = tree
            .iter()
            .position(|item| active.as_deref() == Some(item.key.as_str()))
            .map(|index| index as i32)
            .unwrap_or(-1);
        set_vec_model(self.window.get_sessions(), items, |model| {
            self.window.set_sessions(model)
        });
        self.window.set_active_index(active_index);

        let header = active
            .as_ref()
            .and_then(|key| tree.iter().find(|item| &item.key == key));
        self.window.set_has_session(header.is_some());
        if let Some(item) = header {
            let session = tracker.state(&item.key);
            let state = session.shown_status();
            let info = session.info;
            self.window.set_header(SessionHeader {
                key: item.key.clone().into(),
                name: self.display_name(item),
                claude_id: item.claude_id.clone().into(),
                claude_id_short: short_id(&item.claude_id).into(),
                status: state.code().into(),
                exit_code: exit_code(state),
                model: info.model.clone().into(),
                effort: info.effort.clone().into(),
                context_known: info.context_known,
                context_percent: info.context_percent as f32,
                cost: if info.cost_usd > 0.0 {
                    format!("${:.2}", info.cost_usd).into()
                } else {
                    SharedString::new()
                },
            });
        }
        let error = self.start_error.borrow().clone();
        let error_text = match error {
            Some((key, detail)) if active.as_deref() == Some(key.as_str()) => self
                .window
                .global::<Texts>()
                .invoke_error("start-failed".into(), detail.into()),
            _ => SharedString::new(),
        };
        self.window.set_start_error(error_text);
        drop(tracker);

        let texts = self.window.global::<Texts>();
        let mut options: Vec<SharedString> = vec![texts.invoke_all_changes()];
        options.extend(
            tree.iter()
                .map(|item| texts.invoke_only_session(self.display_name(item))),
        );
        self.window
            .set_git_filter_options(ModelRc::new(VecModel::from(options)));
        let filter = self.git.borrow().filter.min(tree.len());
        self.window.set_git_filter_index(filter as i32);
        if let Some(app) = self.app() {
            app.refresh_home();
            app.update_badge();
        }
    }

    fn wire(self: &Rc<Self>) {
        let window = &self.window;
        let weak = Rc::downgrade(self);
        macro_rules! with {
            ($weak:expr, |$ws:ident| $body:expr) => {{
                let weak = $weak.clone();
                move || {
                    if let Some($ws) = weak.upgrade() {
                        $body
                    }
                }
            }};
        }

        window.on_new_session(with!(weak, |ws| ws.new_session()));
        window.on_select_session({
            let weak = weak.clone();
            move |key, focus_terminal| {
                if let Some(ws) = weak.upgrade() {
                    ws.select(&key, focus_terminal);
                }
            }
        });
        window.on_rename_session({
            let weak = weak.clone();
            move |key, name| {
                if let Some(ws) = weak.upgrade() {
                    if let Err(error) = ws.sessions.rename(&key, &name) {
                        ws.show_error("save-failed", &error.to_string());
                    }
                    ws.refresh_sessions();
                    ws.rebuild_rows();
                }
            }
        });
        window.on_remove_session({
            let weak = weak.clone();
            move |key| {
                if let Some(ws) = weak.upgrade() {
                    ws.ask_remove(&key);
                }
            }
        });
        window.on_confirm_remove({
            let weak = weak.clone();
            move |key| {
                if let Some(ws) = weak.upgrade() {
                    ws.remove(&key);
                }
            }
        });
        window.on_move_session({
            let weak = weak.clone();
            move |key, delta| {
                if let Some(ws) = weak.upgrade() {
                    ws.move_session(&key, delta);
                }
            }
        });
        window.on_reorder_sessions({
            let weak = weak.clone();
            move |from, to| {
                if let Some(ws) = weak.upgrade() {
                    ws.reorder(from as usize, to as usize);
                }
            }
        });
        window.on_copy_session_id({
            let weak = weak.clone();
            move |key| {
                if let Some(ws) = weak.upgrade()
                    && let Some(item) = ws.sessions.find(&key)
                {
                    ws.handle_request(Pane::Claude, Request::Copy(item.claude_id));
                }
            }
        });
        window.on_start_session(with!(weak, |ws| {
            if let Some(key) = ws.active.borrow().clone() {
                ws.start(&key);
            }
        }));
        window.on_show_page({
            let weak = weak.clone();
            move |page| {
                if let Some(ws) = weak.upgrade() {
                    ws.show_page(&page);
                }
            }
        });

        for pane in [Pane::Claude, Pane::Shell] {
            let on_key = {
                let weak = weak.clone();
                move |text: SharedString, control, alt, shift, meta| {
                    weak.upgrade().is_some_and(|ws| {
                        let modifiers = Modifiers {
                            control,
                            alt,
                            shift,
                            meta,
                        };
                        ws.pane_key(pane, &text, modifiers)
                    })
                }
            };
            let on_pointer = {
                let weak = weak.clone();
                move |kind, button, x, y, control, alt, shift| {
                    if let Some(ws) = weak.upgrade() {
                        ws.pane_pointer(pane, kind, button, x, y, control, alt, shift);
                    }
                }
            };
            let on_scrolled = {
                let weak = weak.clone();
                move |dy: f32, x, y, control: bool, shift: bool| {
                    if let Some(ws) = weak.upgrade() {
                        if control && !shift {
                            ws.zoom_wheel(dy);
                            return;
                        }
                        let modifiers = Modifiers {
                            control,
                            shift,
                            ..Default::default()
                        };
                        ws.pane_view(pane).borrow_mut().scroll(dy, x, y, modifiers);
                    }
                }
            };
            let on_geometry = {
                let weak = weak.clone();
                move |width, height| {
                    if let Some(ws) = weak.upgrade() {
                        let scale = ws.window.window().scale_factor();
                        // A collapsed area must not shrink running programs.
                        if width >= 40.0 && height >= 20.0 {
                            ws.pane_view(pane)
                                .borrow_mut()
                                .set_geometry(width, height, scale);
                        }
                    }
                }
            };
            let on_hover = {
                let weak = weak.clone();
                move |x, y| {
                    if let Some(ws) = weak.upgrade() {
                        let over_link = ws.pane_view(pane).borrow_mut().hover(x, y);
                        match pane {
                            Pane::Claude => ws.window.set_terminal_link_hover(over_link),
                            Pane::Shell => ws.window.set_shell_link_hover(over_link),
                        }
                    }
                }
            };
            let on_focus = {
                let weak = weak.clone();
                move |focused| {
                    if let Some(ws) = weak.upgrade() {
                        ws.pane_view(pane).borrow_mut().set_focused(focused);
                        if pane == Pane::Shell {
                            ws.shell.borrow_mut().focused = focused;
                        }
                    }
                }
            };
            match pane {
                Pane::Claude => {
                    window.on_key(on_key);
                    window.on_pointer(on_pointer);
                    window.on_scrolled(on_scrolled);
                    window.on_geometry(on_geometry);
                    window.on_terminal_hover(on_hover);
                    window.on_focus_changed(on_focus);
                }
                Pane::Shell => {
                    window.on_shell_key(on_key);
                    window.on_shell_pointer(on_pointer);
                    window.on_shell_scrolled(on_scrolled);
                    window.on_shell_geometry(on_geometry);
                    window.on_shell_hover(on_hover);
                    window.on_shell_focus_changed(on_focus);
                }
            }
        }
        for pane in [Pane::Claude, Pane::Shell] {
            let on_search = {
                let weak = weak.clone();
                move |text: SharedString| {
                    if let Some(ws) = weak.upgrade() {
                        let found = ws.pane_view(pane).borrow_mut().search(&text);
                        ws.show_search(pane, found);
                    }
                }
            };
            let on_step = {
                let weak = weak.clone();
                move |down: bool| {
                    if let Some(ws) = weak.upgrade() {
                        let found = ws.pane_view(pane).borrow_mut().search_step(down);
                        ws.show_search(pane, found);
                    }
                }
            };
            let on_closed = {
                let weak = weak.clone();
                move || {
                    if let Some(ws) = weak.upgrade() {
                        ws.pane_view(pane).borrow_mut().search_end();
                    }
                }
            };
            match pane {
                Pane::Claude => {
                    window.on_terminal_search(on_search);
                    window.on_terminal_search_step(on_step);
                    window.on_terminal_search_closed(on_closed);
                }
                Pane::Shell => {
                    window.on_shell_search(on_search);
                    window.on_shell_search_step(on_step);
                    window.on_shell_search_closed(on_closed);
                }
            }
        }
        window.on_switcher_search({
            let weak = weak.clone();
            move |text| {
                if let Some(ws) = weak.upgrade() {
                    ws.update_switcher(&text);
                }
            }
        });
        window.on_switcher_choose({
            let weak = weak.clone();
            move |key| {
                if let Some(ws) = weak.upgrade() {
                    ws.window.set_switcher_visible(false);
                    if let Some(target) = ws.app().and_then(|app| app.workspace_of(&key)) {
                        target.reveal(&key);
                    }
                }
            }
        });
        window.on_shell_toggle(with!(weak, |ws| {
            if ws.window.get_shell_visible() {
                ws.hide_shell();
            } else {
                ws.show_shell();
            }
        }));
        window.on_shortcut({
            let weak = weak.clone();
            move |text, control, alt, shift, meta| {
                weak.upgrade().is_some_and(|ws| {
                    let modifiers = Modifiers {
                        control,
                        alt,
                        shift,
                        meta,
                    };
                    ws.shortcut(None, &text, modifiers)
                })
            }
        });
        window.on_shell_kill(with!(weak, |ws| ws.kill_shell()));
        window.on_shell_new_tab(with!(weak, |ws| ws.new_shell()));
        window.on_shell_select_tab({
            let weak = weak.clone();
            move |index| {
                if let Some(ws) = weak.upgrade() {
                    ws.select_shell(index.max(0) as usize);
                    ws.window.invoke_focus_shell();
                }
            }
        });
        window.on_shell_close_tab({
            let weak = weak.clone();
            move |index| {
                if let Some(ws) = weak.upgrade() {
                    ws.close_shell(index.max(0) as usize);
                }
            }
        });
        window.on_shell_restart(with!(weak, |ws| ws.restart_shell()));
        window.on_shell_resized({
            let weak = weak.clone();
            move |height| {
                if let Some(ws) = weak.upgrade()
                    && let Some(app) = ws.app()
                {
                    app.config.borrow_mut().shell_panel_height = height;
                    app.save_config();
                }
            }
        });

        window.on_side_tab_changed({
            let weak = weak.clone();
            move |tab| {
                if let Some(ws) = weak.upgrade()
                    && tab == 1
                {
                    ws.load_commits();
                }
            }
        });
        window.on_plan_copy(with!(weak, |ws| ws.copy_plan()));
        window.on_plan_save(with!(weak, |ws| ws.save_plan()));
        window.on_plan_hide_marks(with!(weak, |ws| ws.hide_plan_marks()));
        window.on_plan_link({
            let weak = weak.clone();
            move |url| {
                if let Some(ws) = weak.upgrade() {
                    ws.handle_request(Pane::Claude, Request::OpenUrl(url.to_string()));
                }
            }
        });
        window.on_plan_toggled({
            let weak = weak.clone();
            move |visible| {
                if let Some(ws) = weak.upgrade()
                    && visible
                {
                    ws.plan_looked_at();
                    ws.load_plan();
                }
            }
        });
        window.on_plan_resized({
            let weak = weak.clone();
            move |width| {
                if let Some(ws) = weak.upgrade()
                    && let Some(app) = ws.app()
                {
                    app.config.borrow_mut().plan_panel_width = width;
                    app.save_config();
                }
            }
        });
        window.on_side_file_selected({
            let weak = weak.clone();
            move |repo, file| {
                if let Some(ws) = weak.upgrade() {
                    ws.show_in_git(repo as usize, file as usize);
                }
            }
        });
        window.on_file_action({
            let weak = weak.clone();
            move |action, repo, file| {
                if let Some(ws) = weak.upgrade() {
                    ws.file_action(&action, repo as usize, file as usize);
                }
            }
        });
        window.on_commit_repo_selected({
            let weak = weak.clone();
            move |index| {
                if let Some(ws) = weak.upgrade() {
                    let path = ws.git.borrow().commit_repos.get(index as usize).cloned();
                    let key = ws.active.borrow().clone();
                    let mut git = ws.git.borrow_mut();
                    if let (Some(key), Some(path)) = (key, path.clone()) {
                        git.commit_repo_by_session.insert(key, path);
                    }
                    git.commit_repo = path;
                    drop(git);
                    ws.update_side_ahead();
                    ws.load_commits();
                }
            }
        });
        window.on_side_resized({
            let weak = weak.clone();
            move |width| {
                if let Some(ws) = weak.upgrade()
                    && let Some(app) = ws.app()
                {
                    app.config.borrow_mut().side_panel_width = width;
                    app.save_config();
                }
            }
        });

        window.on_git_refresh(with!(weak, |ws| ws.refresh_overview()));
        window.on_git_filter_changed({
            let weak = weak.clone();
            move |index| {
                if let Some(ws) = weak.upgrade() {
                    ws.git.borrow_mut().filter = index.max(0) as usize;
                    ws.rebuild_rows();
                }
            }
        });
        window.on_git_only_changed_toggled({
            let weak = weak.clone();
            move |value| {
                if let Some(ws) = weak.upgrade() {
                    ws.git.borrow_mut().only_changed = value;
                    ws.rebuild_rows();
                }
            }
        });
        window.on_git_file_selected({
            let weak = weak.clone();
            move |repo, file| {
                if let Some(ws) = weak.upgrade() {
                    ws.git.borrow_mut().selected = Some((repo as usize, file as usize));
                    ws.rebuild_rows();
                    ws.load_diff(repo as usize, file as usize);
                }
            }
        });

        window.on_git_search({
            let weak = weak.clone();
            move |text| {
                if let Some(ws) = weak.upgrade() {
                    ws.git.borrow_mut().git_search =
                        text.split_whitespace().map(str::to_lowercase).collect();
                    ws.rebuild_rows();
                }
            }
        });
        window.on_commit_repo_search({
            let weak = weak.clone();
            move |text| {
                if let Some(ws) = weak.upgrade() {
                    ws.git.borrow_mut().commit_search = text.to_string();
                    let choices: Vec<RepoChoice> = ws.window.get_commit_repos().iter().collect();
                    ws.show_repo_choices(choices, &text);
                }
            }
        });
        window.on_commit_branch_selected({
            let weak = weak.clone();
            move |index| {
                if let Some(ws) = weak.upgrade() {
                    let branch = ws
                        .git
                        .borrow()
                        .commit_branches
                        .get(index.max(0) as usize)
                        .cloned()
                        .flatten();
                    let repo = ws.git.borrow().commit_repo.clone();
                    if let Some(repo) = repo {
                        let mut git = ws.git.borrow_mut();
                        match branch {
                            Some(branch) => git.branch_by_repo.insert(repo, branch),
                            None => git.branch_by_repo.remove(&repo),
                        };
                    }
                    ws.load_commits();
                }
            }
        });
        window.on_commits_refresh({
            let weak = weak.clone();
            move || {
                if let Some(ws) = weak.upgrade() {
                    ws.load_commits();
                }
            }
        });
        window.on_git_repo_toggled({
            let weak = weak.clone();
            move |repo| {
                if let Some(ws) = weak.upgrade() {
                    ws.toggle_repo(repo, false);
                }
            }
        });
        window.on_side_repo_toggled({
            let weak = weak.clone();
            move |repo| {
                if let Some(ws) = weak.upgrade() {
                    ws.toggle_repo(repo, true);
                }
            }
        });
        window.on_git_expand_all({
            let weak = weak.clone();
            move |expand| {
                if let Some(ws) = weak.upgrade() {
                    let overview = ws.git.borrow().overview.clone();
                    let mut git = ws.git.borrow_mut();
                    git.expanded.clear();
                    if expand && let Some(overview) = overview {
                        git.expanded.extend(
                            overview
                                .repos
                                .iter()
                                .filter(|repo| !repo.changes.is_empty())
                                .map(|repo| repo.repo.path.clone()),
                        );
                    }
                    drop(git);
                    ws.rebuild_rows();
                }
            }
        });
        window.on_side_folder_toggled({
            let weak = weak.clone();
            move |key| {
                if let Some(ws) = weak.upgrade() {
                    {
                        let mut git = ws.git.borrow_mut();
                        if !git.side_collapsed.remove(key.as_str()) {
                            git.side_collapsed.insert(key.to_string());
                        }
                    }
                    ws.rebuild_rows();
                }
            }
        });
        window.on_open_hidden(with!(weak, |ws| ws.open_hidden()));
        window.on_hidden_search({
            let weak = weak.clone();
            move |text| {
                if let Some(ws) = weak.upgrade() {
                    ws.filter_hidden(&text);
                }
            }
        });
        window.on_restore_session({
            let weak = weak.clone();
            move |id| {
                if let Some(ws) = weak.upgrade() {
                    ws.restore(&id);
                }
            }
        });
        {
            let page = settings_page::Page::Workspace(self.id.clone());
            let close = weak.clone();
            let keys = weak.clone();
            let color = weak.clone();
            let stop = weak.clone();
            settings_page::wire(
                &window.global::<crate::SettingsState>(),
                self.app.clone(),
                page,
                settings_page::Hooks {
                    close: Box::new(move || {
                        if let Some(ws) = close.upgrade() {
                            ws.show_page("sessions");
                        }
                    }),
                    shortcut: Box::new(move |text, modifiers| {
                        keys.upgrade()
                            .is_some_and(|ws| ws.shortcut(None, text, modifiers))
                    }),
                    set_color: Box::new(move |index| {
                        if let Some(ws) = color.upgrade()
                            && let Some(app) = ws.app()
                        {
                            app.set_workspace_color(&ws.id, index);
                        }
                    }),
                    stop_agent: Box::new(move || {
                        if let Some(ws) = stop.upgrade() {
                            ws.window.set_confirm_stop(true);
                        }
                    }),
                },
            );
        }
        window.on_open_home(with!(weak, |ws| {
            if let Some(app) = ws.app() {
                app.show_home();
            }
        }));

        window.on_stop_agent(with!(weak, |ws| {
            if let (Some(app), Some(remote)) = (ws.app(), ws.remote()) {
                app.stop_agent(remote.host.clone());
            }
        }));
        window.window().on_close_requested({
            let weak = weak.clone();
            move || {
                if let Some(ws) = weak.upgrade() {
                    // Closing ends local sessions; ask while some still work.
                    let busy = ws.busy_count();
                    if busy > 0 {
                        ws.window.set_confirm_close(busy as i32);
                        return slint::CloseRequestResponse::KeepWindowShown;
                    }
                    ws.close_now();
                }
                slint::CloseRequestResponse::HideWindow
            }
        });
        window.on_close_confirmed(with!(weak, |ws| {
            ws.window.set_confirm_close(0);
            ws.close_now();
            let _ = ws.window.hide();
        }));
    }

    fn handle_request(&self, pane: Pane, request: Request) {
        let Some(app) = self.app() else { return };
        match request {
            Request::None => {}
            Request::Copy(text) => {
                if let Err(error) = app.with_clipboard(|clipboard| clipboard.set_text(text)) {
                    self.show_error("clipboard", &error);
                }
            }
            Request::Paste => match app.with_clipboard(|clipboard| clipboard.get_text()) {
                Ok(Ok(text)) => self.pane_view(pane).borrow_mut().paste(&text),
                Ok(Err(_)) => {}
                Err(error) => self.show_error("clipboard", &error),
            },
            Request::PasteClipboard => self.paste_clipboard(pane),
            Request::OpenUrl(url) => {
                if crate::terminal::is_web_link(&url) {
                    let _ = open::that_detached(url);
                }
            }
        }
    }

    // ---- terminals of the window ----

    fn pane_view(&self, pane: Pane) -> &RefCell<TerminalView> {
        match pane {
            Pane::Claude => &self.view,
            Pane::Shell => &self.shell_view,
        }
    }

    /// A key in one of the terminals. App shortcuts first, then the program.
    fn pane_key(&self, pane: Pane, text: &str, modifiers: Modifiers) -> bool {
        if pane == Pane::Shell && self.active_shell_ended() && matches!(text, "\n" | "\r") {
            self.restart_shell();
            return true;
        }
        if self.shortcut(Some(pane), text, modifiers) {
            return true;
        }
        let (handled, request) = self.pane_view(pane).borrow_mut().key(text, modifiers);
        self.handle_request(pane, request);
        handled
    }

    /// A key that may be one of the app's shortcuts; `pane` is the terminal
    /// it was pressed in, if any. Returns whether it was used.
    fn shortcut(&self, pane: Option<Pane>, text: &str, modifiers: Modifiers) -> bool {
        let Some(app) = self.app() else { return false };
        let action = app.keymap.borrow().of_event(text, modifiers);
        match action {
            Some(action) => self.run_action(action, pane),
            None => false,
        }
    }

    fn run_action(&self, action: keymap::Action, pane: Option<Pane>) -> bool {
        use keymap::Action;
        match action {
            Action::Switcher => self.open_switcher(),
            Action::Git => {
                if self.window.get_page() == "git" {
                    self.show_page("sessions");
                } else {
                    self.open_git_for_active();
                }
            }
            Action::Changes => self.focus_changes(),
            Action::Shell => self.shell_shortcut(pane.unwrap_or(Pane::Claude)),
            Action::PreviousSession => self.select_neighbour(-1),
            Action::NextSession => self.select_neighbour(1),
            Action::NewSession => self.new_session(),
            Action::Settings => {
                if self.window.get_page() == "settings" {
                    self.show_page("sessions");
                } else {
                    self.show_page("settings");
                }
            }
            Action::ZoomIn => self.zoom(1),
            Action::ZoomOut => self.zoom(-1),
            Action::ZoomReset => self.zoom(0),
            Action::Find | Action::Copy | Action::Paste | Action::PageUp | Action::PageDown => {
                let Some(pane) = pane else { return false };
                match action {
                    Action::Find => match pane {
                        Pane::Claude => self.window.invoke_open_search(),
                        Pane::Shell => self.window.invoke_shell_open_search(),
                    },
                    Action::Copy => {
                        let text = self.pane_view(pane).borrow().selection_text();
                        if let Some(text) = text {
                            self.handle_request(pane, Request::Copy(text));
                        }
                    }
                    Action::Paste => self.handle_request(pane, Request::Paste),
                    // Full-screen programs without history get the key.
                    _ => {
                        return self
                            .pane_view(pane)
                            .borrow_mut()
                            .scroll_page(action == Action::PageUp);
                    }
                }
            }
        }
        true
    }

    #[allow(clippy::too_many_arguments)]
    fn pane_pointer(
        &self,
        pane: Pane,
        kind: i32,
        button: i32,
        x: f32,
        y: f32,
        control: bool,
        alt: bool,
        shift: bool,
    ) {
        let kind = match kind {
            0 => MouseKind::Press,
            1 => MouseKind::Release,
            _ => MouseKind::Motion,
        };
        let button = match button {
            0 => Some(MouseButton::Left),
            1 => Some(MouseButton::Middle),
            2 => Some(MouseButton::Right),
            _ => None,
        };
        let modifiers = Modifiers {
            control,
            alt,
            shift,
            meta: false,
        };
        let request = self
            .pane_view(pane)
            .borrow_mut()
            .pointer(kind, button, x, y, modifiers);
        self.handle_request(pane, request);
    }

    // ---- the shells ----

    /// The terminal key of one of the shells; for a remote workspace the one
    /// the agent uses.
    fn shell_key(&self, number: u32) -> String {
        match self.host.remote() {
            Some(remote) => protocol::shell_key(&remote.agent_id, number),
            None => format!("shell-{}-{number}", self.id),
        }
    }

    /// The number of the shell a terminal key belongs to.
    fn shell_of(&self, key: &str) -> Option<u32> {
        match self.host.remote() {
            Some(remote) => protocol::shell_of(&remote.agent_id, key),
            None => protocol::shell_of(&self.id, key),
        }
    }

    fn active_shell_key(&self) -> Option<String> {
        let shells = self.shell.borrow();
        let number = shells.tabs.get(shells.active)?.number;
        drop(shells);
        Some(self.shell_key(number))
    }

    /// Ctrl+Shift+T: opens the panel, moves the focus into it, or hides it
    /// when it has the focus.
    fn shell_shortcut(&self, from: Pane) {
        if !self.window.get_shell_visible() {
            self.show_shell();
        } else if from == Pane::Shell || self.shell.borrow().focused {
            self.hide_shell();
        } else {
            self.window.invoke_focus_shell();
        }
    }

    fn show_shell(&self) {
        self.window.set_shell_visible(true);
        if self.shell.borrow().tabs.is_empty() {
            // Shells that run at the agent come back as they were.
            let running = std::mem::take(&mut *self.remote_shells.borrow_mut());
            if running.is_empty() {
                self.new_shell();
            } else {
                for number in running {
                    self.add_shell_tab(number);
                    let key = self.shell_key(number);
                    self.attach_remote_to(&key, Pane::Shell);
                }
                self.select_shell(0);
            }
        }
        self.shell_view.borrow_mut().mark_dirty();
        self.focus_shell_soon();
    }

    /// The panel gets its size in the next layout pass.
    fn focus_shell_soon(&self) {
        let weak = self.app.clone();
        let id = self.id.clone();
        slint::Timer::single_shot(Duration::from_millis(30), move || {
            if let Some(app) = weak.upgrade()
                && let Some(ws) = app.workspaces.borrow().get(&id).cloned()
            {
                ws.window.invoke_focus_shell();
            }
        });
    }

    fn hide_shell(&self) {
        self.window.set_shell_visible(false);
        self.window.invoke_focus_terminal();
    }

    fn add_shell_tab(&self, number: u32) {
        let mut shells = self.shell.borrow_mut();
        shells.next = shells.next.max(number + 1);
        shells.tabs.push(ShellTab {
            number,
            terminal: None,
            exit: None,
        });
    }

    /// A new tab with a new shell.
    fn new_shell(&self) {
        let number = {
            let shells = self.shell.borrow();
            shells.next.max(1)
        };
        self.add_shell_tab(number);
        let index = self.shell.borrow().tabs.len() - 1;
        self.select_shell(index);
        self.start_shell(number);
        self.focus_shell_soon();
    }

    /// Shows a tab's shell in the terminal.
    fn select_shell(&self, index: usize) {
        let terminal = {
            let mut shells = self.shell.borrow_mut();
            if index >= shells.tabs.len() {
                return;
            }
            shells.active = index;
            shells.tabs[index].terminal.clone()
        };
        self.shell_view.borrow_mut().attach(terminal);
        self.refresh_shells();
    }

    /// Tabs, the chosen one and how its shell ended, for the panel.
    fn refresh_shells(&self) {
        let shells = self.shell.borrow();
        let tabs: Vec<crate::ShellTab> = shells
            .tabs
            .iter()
            .map(|tab| crate::ShellTab {
                number: tab.number as i32,
                exited: tab.exit.is_some(),
            })
            .collect();
        let exit = shells.tabs.get(shells.active).and_then(|tab| tab.exit);
        self.window.set_shell_active_tab(shells.active as i32);
        drop(shells);
        self.window
            .set_shell_tabs(ModelRc::new(VecModel::from(tabs)));
        let text = match exit {
            Some(code) => self.window.global::<Texts>().invoke_shell_exited(code),
            None => SharedString::new(),
        };
        self.window.set_shell_exit(text);
        self.shell_view.borrow_mut().mark_dirty();
    }

    /// Starts a shell: here, or at the agent.
    fn start_shell(&self, number: u32) {
        let size = self.shell_view.borrow().grid_size();
        let key = self.shell_key(number);
        if let Some(remote) = self.host.remote() {
            let request = ProtocolRequest::StartShell {
                workspace: remote.agent_id.clone(),
                shell: number,
                cols: size.cols,
                rows: size.rows,
            };
            let id = self.id.clone();
            remote.request(request, move |result| {
                post(move |app| {
                    let Some(ws) = app.workspaces.borrow().get(&id).cloned() else {
                        return;
                    };
                    match result {
                        Ok(_) => ws.attach_remote_to(&key, Pane::Shell),
                        Err(error) => ws.show_error("start-failed", &error),
                    }
                });
            });
            return;
        }
        let spec = StartSpec {
            command: String::new(),
            args: Vec::new(),
            env: Vec::new(),
            dir: self.path.clone(),
            shell: true,
            cols: size.cols,
            rows: size.rows,
        };
        let listener = Arc::new(Listener {
            workspace_id: self.id.clone(),
            outputs: self.outputs.clone(),
        });
        match Terminal::spawn(&key, &spec, listener) {
            Ok(terminal) => self.shell_terminal_ready(number, Arc::new(terminal)),
            Err(error) => self.show_error("start-failed", &format!("{error:#}")),
        }
    }

    /// A shell's terminal runs (here) or is mirrored (from the agent).
    fn shell_terminal_ready(&self, number: u32, terminal: Arc<Terminal>) {
        let active = {
            let mut shells = self.shell.borrow_mut();
            let active = shells.tabs.get(shells.active).map(|tab| tab.number);
            let Some(tab) = shells.tabs.iter_mut().find(|tab| tab.number == number) else {
                return;
            };
            tab.terminal = Some(terminal.clone());
            tab.exit = None;
            active == Some(number)
        };
        if active {
            self.shell_view.borrow_mut().attach(Some(terminal));
        }
        self.refresh_shells();
    }

    /// Ends the chosen shell; its tab stays with how it ended.
    fn kill_shell(&self) {
        let terminal = {
            let shells = self.shell.borrow();
            shells
                .tabs
                .get(shells.active)
                .and_then(|tab| tab.terminal.clone())
        };
        if let Some(terminal) = terminal {
            terminal.kill();
        }
    }

    /// Ends a tab's shell and removes the tab; the last one hides the panel.
    fn close_shell(&self, index: usize) {
        let tab = {
            let mut shells = self.shell.borrow_mut();
            if index >= shells.tabs.len() {
                return;
            }
            let tab = shells.tabs.remove(index);
            if shells.active >= shells.tabs.len() {
                shells.active = shells.tabs.len().saturating_sub(1);
            }
            tab
        };
        if let Some(terminal) = tab.terminal {
            terminal.kill();
            if let Some(client) = self.host.remote().and_then(RemoteWorkspace::client) {
                client.detach(&terminal);
            }
        }
        if self.shell.borrow().tabs.is_empty() {
            self.shell_view.borrow_mut().attach(None);
            self.refresh_shells();
            self.hide_shell();
            return;
        }
        let active = self.shell.borrow().active;
        self.select_shell(active);
    }

    /// Starts the chosen shell again after it ended.
    fn restart_shell(&self) {
        let number = {
            let mut shells = self.shell.borrow_mut();
            let active = shells.active;
            let Some(tab) = shells.tabs.get_mut(active) else {
                return;
            };
            if tab.exit.is_none() && tab.terminal.is_some() {
                return;
            }
            tab.terminal = None;
            tab.exit = None;
            tab.number
        };
        self.shell_view.borrow_mut().attach(None);
        self.refresh_shells();
        self.start_shell(number);
        self.window.invoke_focus_shell();
    }

    fn shell_exited(&self, number: u32, code: i32) {
        {
            let mut shells = self.shell.borrow_mut();
            let Some(tab) = shells.tabs.iter_mut().find(|tab| tab.number == number) else {
                return;
            };
            tab.exit = Some(code);
        }
        self.refresh_shells();
    }

    /// Whether the chosen shell ended.
    fn active_shell_ended(&self) -> bool {
        let shells = self.shell.borrow();
        shells
            .tabs
            .get(shells.active)
            .is_some_and(|tab| tab.exit.is_some())
    }

    /// Renders the active terminal when it printed something.
    pub fn tick(&self) {
        if self.closed.get() {
            return;
        }
        let printed: HashSet<String> =
            std::mem::take(&mut *self.outputs.lock().expect("outputs poisoned"));
        let mut view = self.view.borrow_mut();
        view.settle_resize();
        if let Some(active) = self.active.borrow().as_ref()
            && printed.contains(active)
        {
            view.mark_dirty();
        }
        if let Some(image) = view.render() {
            self.window.set_frame(image);
            let (offset, history, screen) = view.scroll_state().unwrap_or((0, 0, 0));
            self.window.set_scroll_offset(offset as i32);
            self.window.set_scroll_history(history as i32);
            self.window.set_scroll_screen(screen as i32);
        }
        drop(view);
        let mut shell = self.shell_view.borrow_mut();
        shell.settle_resize();
        if !self.window.get_shell_visible() {
            return;
        }
        if self
            .active_shell_key()
            .is_some_and(|key| printed.contains(&key))
        {
            shell.mark_dirty();
        }
        if let Some(image) = shell.render() {
            self.window.set_shell_frame(image);
            let (offset, history, screen) = shell.scroll_state().unwrap_or((0, 0, 0));
            self.window.set_shell_scroll_offset(offset as i32);
            self.window.set_shell_scroll_history(history as i32);
            self.window.set_shell_scroll_screen(screen as i32);
        }
    }

    /// Periodic work: scheduled refreshes and the automatic refresh of a
    /// visible overview while the window has focus.
    pub fn slow_tick(&self) {
        if self.closed.get() {
            return;
        }
        // The times in the tree count minutes.
        let minute = domain::tracker::millis(SystemTime::now()) / 60_000;
        if minute != self.shown_minute.get() {
            self.refresh_sessions();
        }
        let now = Instant::now();
        let (due, last) = {
            let git = self.git.borrow();
            (git.refresh_at.is_some_and(|at| at <= now), git.last_refresh)
        };
        let visible = self.window.get_page() == "git"
            || (self.window.get_has_session() && self.window.get_side_visible());
        let stale = last.is_none_or(|last| now.duration_since(last) >= AUTO_REFRESH);
        if due
            || (visible
                && stale
                && util::window_has_focus(self.window.window())
                && self.window.window().is_visible())
        {
            self.git.borrow_mut().refresh_at = None;
            self.refresh_overview();
        }
    }

    /// Asks for a refresh soon (after edits).
    pub fn request_refresh(&self) {
        let at = Instant::now() + EDIT_REFRESH_DELAY;
        let mut git = self.git.borrow_mut();
        if git.refresh_at.is_none_or(|current| current > at) {
            git.refresh_at = Some(at);
        }
    }

    fn new_session(&self) {
        let id = uuid::Uuid::new_v4().to_string();
        let session = Session {
            key: id.clone(),
            claude_id: id.clone(),
            name: DEFAULT_NAME.to_owned(),
            renamed: false,
        };
        if let Err(error) = self.sessions.add(session) {
            self.show_error("save-failed", &error.to_string());
            return;
        }
        self.select(&id, true);
    }

    /// Selects the previous or next session and keeps typing in the terminal.
    fn select_neighbour(&self, delta: i32) {
        let tree = self.sessions.tree();
        if tree.is_empty() {
            return;
        }
        let current = self.active.borrow().clone();
        let index = current
            .and_then(|key| tree.iter().position(|item| item.key == key))
            .map(|index| index as i32 + delta)
            .unwrap_or(0)
            .clamp(0, tree.len() as i32 - 1);
        if let Some(item) = tree.get(index as usize) {
            self.select(&item.key, true);
        }
    }

    /// Shows a session; a session that never ran starts now.
    fn select(&self, key: &str, focus_terminal: bool) {
        if self.sessions.find(key).is_none() {
            return;
        }
        *self.active.borrow_mut() = Some(key.to_owned());
        let state = self.tracker.borrow().status(key);
        self.tracker.borrow_mut().seen(key, SystemTime::now());
        self.tell_seen(key);
        let terminal = self.terminals.borrow().get(key).cloned();
        let missing = terminal.is_none();
        self.view.borrow_mut().attach(terminal);
        if state == Status::NotStarted {
            self.start(key);
        } else if missing && state.is_running() && self.host.remote().is_some() {
            self.attach_remote(key);
        }
        self.window.set_page("sessions".into());
        {
            let mut git = self.git.borrow_mut();
            git.side_selected = None;
            git.commit_repo = None;
        }
        self.update_commit_repos();
        self.load_plan();
        self.refresh_sessions();
        self.rebuild_rows();
        if focus_terminal {
            self.window.invoke_focus_terminal();
        }
    }

    /// Starts the terminal of a session: resumed when its transcript exists,
    /// created with the app's ID otherwise.
    fn start(&self, key: &str) {
        let Some(app) = self.app() else { return };
        let Some(item) = self.sessions.find(key) else {
            return;
        };
        if self.tracker.borrow().status(key).is_running() {
            return;
        }
        if self.host.remote().is_some() {
            self.start_remote(key, &item);
            return;
        }
        let config = app.config();
        let settings_path = AppPaths::session_settings(&self.data_dir, key);
        let status_command = util::status_line_command(&app.hooks.status_url(key));
        let settings =
            claude::session_settings(&app.hooks.hook_url(key), status_command.as_deref());
        let written = serde_json::to_vec_pretty(&settings)
            .map_err(std::io::Error::other)
            .and_then(|bytes| write_atomic(&settings_path, &bytes));
        if let Err(error) = written {
            self.fail_start(key, error.to_string());
            return;
        }
        let mut args = if claude::transcript_exists(&self.project_dir, &item.claude_id) {
            vec!["--resume".to_owned(), item.claude_id.clone()]
        } else {
            vec!["--session-id".to_owned(), item.claude_id.clone()]
        };
        args.push("--settings".to_owned());
        args.push(settings_path.to_string_lossy().into_owned());
        args.extend(config.extra_args.iter().map(|arg| arg.trim().to_owned()));
        let size = self.view.borrow().grid_size();
        let spec = StartSpec {
            command: config.command.clone(),
            args,
            // Claude Code multiplies wheel steps by this; the terminal view
            // repeats the steps instead, so the speed can change at any time.
            env: vec![("CLAUDE_CODE_SCROLL_SPEED".to_owned(), "1".to_owned())],
            dir: self.path.clone(),
            shell: false,
            cols: size.cols,
            rows: size.rows,
        };
        let listener = Arc::new(Listener {
            workspace_id: self.id.clone(),
            outputs: self.outputs.clone(),
        });
        match Terminal::spawn(key, &spec, listener) {
            Ok(terminal) => {
                let terminal = Arc::new(terminal);
                self.terminals
                    .borrow_mut()
                    .insert(key.to_owned(), terminal.clone());
                self.tracker.borrow_mut().started(key, SystemTime::now());
                self.start_error.borrow_mut().take();
                if self.active.borrow().as_deref() == Some(key) {
                    self.view.borrow_mut().attach(Some(terminal));
                }
            }
            Err(error) => self.fail_start(key, format!("{error:#}")),
        }
        self.refresh_sessions();
    }

    fn fail_start(&self, key: &str, detail: String) {
        *self.start_error.borrow_mut() = Some((key.to_owned(), detail));
        self.tracker.borrow_mut().exited(key, -1, SystemTime::now());
        self.refresh_sessions();
    }

    fn on_exit(&self, key: &str, exit_code: i32) {
        if let Some(number) = self.shell_of(key) {
            self.shell_exited(number, exit_code);
            return;
        }
        self.tracker
            .borrow_mut()
            .exited(key, exit_code, SystemTime::now());
        self.view.borrow_mut().mark_dirty();
        self.refresh_sessions();
    }

    fn ask_remove(&self, key: &str) {
        let running = self.tracker.borrow().status(key).is_running();
        if !running {
            self.remove(key);
            return;
        }
        let Some(item) = self.sessions.find(key) else {
            return;
        };
        let message = self
            .window
            .global::<Texts>()
            .invoke_remove_question(self.display_name(&item));
        self.window.set_confirm_message(message);
        self.window.set_confirm_key(key.into());
    }

    /// Ends the terminal and hides the session; the conversation stays.
    fn remove(&self, key: &str) {
        let terminal = self.terminals.borrow_mut().remove(key);
        if let Some(remote) = self.host.remote() {
            if let (Some(client), Some(terminal)) = (remote.client(), terminal) {
                client.detach(&terminal);
            }
            let request = ProtocolRequest::RemoveSession {
                workspace: remote.agent_id.clone(),
                key: key.to_owned(),
            };
            remote.request(request, |_| {});
        } else if let Some(terminal) = terminal {
            terminal.kill();
        }
        let _ = std::fs::remove_file(AppPaths::session_settings(&self.data_dir, key));
        self.tracker.borrow_mut().forget(key);
        if let Err(error) = self.sessions.remove(key) {
            self.show_error("save-failed", &error.to_string());
        }
        if self.active.borrow().as_deref() == Some(key) {
            *self.active.borrow_mut() = None;
            self.view.borrow_mut().attach(None);
        }
        self.git.borrow_mut().filter = 0;
        self.refresh_sessions();
        self.rebuild_rows();
        self.window.invoke_focus_tree();
    }

    fn move_session(&self, key: &str, delta: i32) {
        let mut keys: Vec<String> = self
            .sessions
            .tree()
            .into_iter()
            .map(|item| item.key)
            .collect();
        let Some(index) = keys.iter().position(|item| item == key) else {
            return;
        };
        let target = (index as i32 + delta).clamp(0, keys.len() as i32 - 1) as usize;
        let moved = keys.remove(index);
        keys.insert(target, moved);
        self.save_order(&keys);
    }

    fn reorder(&self, from: usize, to: usize) {
        let mut keys: Vec<String> = self
            .sessions
            .tree()
            .into_iter()
            .map(|item| item.key)
            .collect();
        if from >= keys.len() || to >= keys.len() {
            return;
        }
        let moved = keys.remove(from);
        keys.insert(to, moved);
        self.save_order(&keys);
    }

    fn save_order(&self, keys: &[String]) {
        if let Err(error) = self.sessions.reorder(keys) {
            self.show_error("save-failed", &error.to_string());
        }
        self.git.borrow_mut().filter = 0;
        self.refresh_sessions();
        self.rebuild_rows();
    }

    fn show_page(&self, page: &str) {
        let Some(app) = self.app() else { return };
        if self.window.get_page() == "settings" && page != "settings" {
            settings_page::flush(&app);
        }
        self.window.set_page(page.into());
        match page {
            "git" => self.refresh_overview(),
            "settings" => {
                settings_page::open(&app, &settings_page::Page::Workspace(self.id.clone()))
            }
            _ => self.window.invoke_focus_terminal(),
        }
    }

    fn open_git_for_active(&self) {
        self.filter_git_to_active();
        self.show_page("git");
        self.rebuild_rows();
    }

    /// Filters the git page to the active session.
    fn filter_git_to_active(&self) {
        let active = self.active.borrow().clone();
        let index = active
            .and_then(|key| self.sessions.tree().iter().position(|item| item.key == key))
            .map(|index| index + 1)
            .unwrap_or(0);
        self.git.borrow_mut().filter = index;
        self.window.set_git_filter_index(index as i32);
    }

    /// A file of the session's panel on the git page, with its diff. The
    /// page shows the session's files, unless the file is not among them.
    fn show_in_git(&self, repo_index: usize, file_index: usize) {
        let owned = {
            let git = self.git.borrow();
            let active = self.active.borrow();
            git.overview
                .as_ref()
                .and_then(|overview| overview.repos.get(repo_index)?.changes.get(file_index))
                .is_some_and(|change| {
                    active
                        .as_deref()
                        .is_some_and(|key| change.sessions.iter().any(|owner| owner == key))
                })
        };
        if owned {
            self.filter_git_to_active();
        } else {
            self.git.borrow_mut().filter = 0;
            self.window.set_git_filter_index(0);
        }
        {
            let mut git = self.git.borrow_mut();
            git.side_selected = Some((repo_index, file_index));
            git.selected = Some((repo_index, file_index));
            let path = git
                .overview
                .as_ref()
                .and_then(|overview| overview.repos.get(repo_index))
                .map(|repo| repo.repo.path.clone());
            if let Some(path) = path {
                git.expanded.insert(path);
            }
        }
        self.show_page("git");
        self.rebuild_rows();
        let row = self.window.get_git_rows().iter().position(|row| {
            row.row_kind == "file" && row.repo == repo_index as i32 && row.file == file_index as i32
        });
        self.window.set_git_cursor(row.map_or(-1, |row| row as i32));
        self.load_diff(repo_index, file_index);
    }

    /// The sessions of this workspace for the quick switcher, with the
    /// workspace name and how urgent each is.
    pub fn switch_items(&self) -> Vec<(u8, SwitchItem)> {
        let tracker = self.tracker.borrow();
        let now = domain::tracker::millis(SystemTime::now());
        let workspace = self.window.get_workspace_name();
        self.sessions
            .tree()
            .iter()
            .map(|item| {
                let session = tracker.state(&item.key);
                let status = session.shown_status();
                (
                    attention_rank(status),
                    SwitchItem {
                        key: item.key.clone().into(),
                        name: self.display_name(item),
                        workspace: workspace.clone(),
                        status: status.code().into(),
                        minutes: minutes_in(&session, now),
                    },
                )
            })
            .collect()
    }

    fn open_switcher(&self) {
        self.window.set_switcher_current(0);
        self.update_switcher("");
        self.window.set_switcher_visible(true);
    }

    /// Sessions of every open window whose name or workspace has all words
    /// of the query; this window's first among equally urgent ones.
    fn update_switcher(&self, query: &str) {
        let Some(app) = self.app() else { return };
        let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
        let mut workspaces: Vec<Rc<Workspace>> =
            app.workspaces.borrow().values().cloned().collect();
        workspaces.sort_by_key(|workspace| {
            (
                workspace.id != self.id,
                workspace.window.get_workspace_name().to_lowercase(),
            )
        });
        let mut items: Vec<(u8, usize, SwitchItem)> = Vec::new();
        for workspace in &workspaces {
            for (rank, item) in workspace.switch_items() {
                let text = format!("{} {}", item.name, item.workspace).to_lowercase();
                if words.iter().all(|word| text.contains(word.as_str())) {
                    items.push((rank, items.len(), item));
                }
            }
        }
        items.sort_by_key(|(rank, order, _)| (*rank, *order));
        let items: Vec<SwitchItem> = items.into_iter().map(|(_, _, item)| item).collect();
        self.window
            .set_switcher_items(ModelRc::new(VecModel::from(items)));
    }

    /// The match shown by a terminal's search bar, and how many there are.
    fn show_search(&self, pane: Pane, (index, count): (usize, usize)) {
        let (index, count) = (index as i32, count as i32);
        match pane {
            Pane::Claude => {
                self.window.set_search_index(index);
                self.window.set_search_count(count);
            }
            Pane::Shell => {
                self.window.set_shell_search_index(index);
                self.window.set_shell_search_count(count);
            }
        }
    }

    /// Ctrl+Shift+E: the keyboard to the session's changes in the panel.
    fn focus_changes(&self) {
        if !self.window.get_has_session() {
            return;
        }
        self.window.set_side_visible(true);
        // The plan takes the panel's place while shown.
        self.window.set_plan_visible(false);
        let switched = self.window.get_side_tab() != 0;
        self.window.set_side_tab(0);
        let window = self.window.as_weak();
        let request = move || {
            if let Some(window) = window.upgrade() {
                window.set_side_focus_request(window.get_side_focus_request() + 1);
            }
        };
        if switched {
            // The list is created with the tab; ask once it exists.
            slint::Timer::single_shot(Duration::from_millis(30), request);
        } else {
            request();
        }
    }

    /// An action from the menu of a changed file.
    fn file_action(&self, action: &str, repo_index: usize, file_index: usize) {
        if action == "git" {
            self.show_in_git(repo_index, file_index);
            return;
        }
        let Some((repo_path, repo_rel, change)) = ({
            let git = self.git.borrow();
            git.overview.as_ref().and_then(|overview| {
                let repo = overview.repos.get(repo_index)?;
                let change = repo.changes.get(file_index)?;
                Some((
                    repo.repo.path.clone(),
                    repo.repo.rel.clone(),
                    change.change.path.trim_end_matches('/').to_owned(),
                ))
            })
        }) else {
            return;
        };
        let full = repo_path.join(&change);
        match action {
            "open" | "folder" if self.host.remote().is_none() => {
                let target = if action == "open" {
                    full
                } else {
                    full.parent().map(PathBuf::from).unwrap_or(repo_path)
                };
                if let Err(error) = open::that_detached(&target) {
                    self.show_error("open-failed", &format!("{}: {error}", target.display()));
                }
            }
            "copy" | "copy-relative" => {
                let text = if action == "copy" {
                    domain::workspace::join_path(&repo_path.to_string_lossy(), &change)
                } else if repo_rel.is_empty() {
                    change
                } else {
                    format!("{repo_rel}/{change}")
                };
                let Some(app) = self.app() else { return };
                if let Err(error) = app.with_clipboard(|clipboard| clipboard.set_text(text)) {
                    self.show_error("clipboard", &error);
                }
            }
            _ => {}
        }
    }

    pub fn on_hook(&self, event: HookEvent) {
        let key = event.key.clone();
        if !self.tracker.borrow().status(&key).is_running() {
            return;
        }
        let now = SystemTime::now();
        let change = HookKind::of(&event.event_name, &event.notification_type)
            .and_then(|kind| self.tracker.borrow_mut().hook(&key, kind, now));
        if let Some((before, _)) = change {
            if self.looking_at(&key) {
                self.tracker.borrow_mut().seen(&key, now);
            }
            let after = self.tracker.borrow().state(&key).shown_status();
            self.announce(&key, before.shown_status(), after);
        }
        self.after_hook(&event);
    }

    /// What a hook call means beyond the state: a new conversation ID, edits
    /// to show, a title to pick up.
    fn after_hook(&self, event: &HookEvent) {
        let key = event.key.clone();
        if event.event_name == "PostToolUse"
            && (claude::is_edit_tool(&event.tool_name) || event.tool_name == "ExitPlanMode")
        {
            self.request_refresh();
        }
        self.follow_claude_session(event);
        self.follow_title(&key);
        if event.event_name == "Stop" {
            self.request_refresh();
            let weak = self.app.clone();
            let (id, key) = (self.id.clone(), key.clone());
            let timer = slint::Timer::default();
            timer.start(slint::TimerMode::SingleShot, LATE_TITLE_DELAY, move || {
                if let Some(app) = weak.upgrade()
                    && let Some(ws) = app.workspaces.borrow().get(&id).cloned()
                {
                    ws.follow_title(&key);
                }
            });
            let mut timers = self.timers.borrow_mut();
            timers.retain(|timer| timer.running());
            timers.push(timer);
        }
        self.refresh_sessions();
    }

    /// Whether the user has the session's terminal in front of them.
    fn looking_at(&self, key: &str) -> bool {
        self.active.borrow().as_deref() == Some(key)
            && self.window.get_page() == "sessions"
            && util::window_has_focus(self.window.window())
    }

    /// A desktop notification when a session finished while the user looked
    /// elsewhere, or waits for them; clicking it shows the session.
    fn announce(&self, key: &str, current: Status, next: Status) {
        let finished = current == Status::Working && next == Status::DoneInBackground;
        let waiting = next == Status::NeedsInput;
        if !(finished || waiting) || self.looking_at(key) {
            return;
        }
        crate::attention::request_attention(self.window.window(), true);
        let Some(app) = self.app() else { return };
        if !app.config().notifications {
            return;
        }
        let Some(item) = self.sessions.find(key) else {
            return;
        };
        let texts = self.window.global::<Texts>();
        let workspace = folder_name(&self.path_text);
        let body = if waiting {
            texts.invoke_notify_waiting(workspace.into())
        } else {
            texts.invoke_notify_finished(workspace.into())
        };
        let key = key.to_owned();
        crate::attention::notify(self.display_name(&item).into(), body.into(), move || {
            post(move |app| {
                if let Some(workspace) = app.workspace_of(&key) {
                    workspace.reveal(&key);
                }
            });
        });
    }

    /// Brings the window forward at Settings › Updates.
    pub fn show_updates(&self) {
        self.bring_forward();
        if let Some(app) = self.app() {
            self.window.set_page("settings".into());
            settings_page::open_at(
                &app,
                &settings_page::Page::Workspace(self.id.clone()),
                "updates",
            );
        }
    }

    /// Brings the window forward with a session shown.
    pub fn reveal(&self, key: &str) {
        self.bring_forward();
        self.select(key, true);
    }

    // ---- remote workspaces ----

    /// A workspace on another computer, as its agent describes it.
    pub fn open_remote(
        app: &Rc<App>,
        id: String,
        host: String,
        link: Link,
        info: WorkspaceInfo,
    ) -> anyhow::Result<Rc<Self>> {
        let agent_id = info.id.clone();
        let (save_link, save_id) = (link.clone(), agent_id.clone());
        let sessions = SessionStore::from_document(
            &info.tree,
            Persist::With(Box::new(move |bytes| {
                let client = save_link.lock().expect("link poisoned").clone();
                let Some(client) = client else {
                    return Err(std::io::Error::other("not connected"));
                };
                let request = ProtocolRequest::SaveTree {
                    workspace: save_id.clone(),
                    tree: String::from_utf8_lossy(bytes).into_owned(),
                };
                client.request(request, |_| {});
                Ok(())
            })),
        );
        let path_text = crate::remote::remote_uri(&host, &info.path);
        let host = Host::Remote(RemoteWorkspace {
            host,
            agent_id,
            link,
        });
        let workspace = Self::create(
            app,
            id,
            PathBuf::from(&info.path),
            path_text,
            host,
            sessions,
            PathBuf::new(),
        )?;
        if let Some(remote) = workspace.remote() {
            workspace.window.set_remote_host(remote.host.clone().into());
        }
        workspace.apply_remote(info);
        Ok(workspace)
    }

    /// The folder; on another computer for a remote workspace.
    pub fn path(&self) -> &std::path::Path {
        &self.path
    }

    pub fn remote(&self) -> Option<&RemoteWorkspace> {
        self.host.remote()
    }

    /// Takes over the tree and session states the agent keeps.
    fn apply_remote(&self, info: WorkspaceInfo) {
        if self.shell.borrow().tabs.is_empty() {
            *self.remote_shells.borrow_mut() = info.shells.clone();
        }
        if !info.tree.is_empty() {
            self.sessions.replace_document(&info.tree);
        }
        {
            let mut tracker = self.tracker.borrow_mut();
            for (key, state) in info.sessions {
                tracker.set_state(&key, state);
            }
        }
        self.refresh_sessions();
        self.rebuild_rows();
    }

    /// The connection is back: fresh state, fresh mirrors.
    pub fn reconnected(&self, client: Arc<RemoteClient>, info: WorkspaceInfo) {
        let Some(remote) = self.host.remote() else {
            return;
        };
        *remote.link.lock().expect("link poisoned") = Some(client);
        self.terminals.borrow_mut().clear();
        self.view.borrow_mut().attach(None);
        self.window.set_message(SharedString::new());
        // The shells in tabs: mirrored again while they run there, the
        // others ended while the connection was down.
        let numbers: Vec<(u32, bool)> = self
            .shell
            .borrow_mut()
            .tabs
            .iter_mut()
            .map(|tab| {
                (
                    tab.number,
                    tab.terminal.take().is_some() && tab.exit.is_none(),
                )
            })
            .collect();
        self.shell_view.borrow_mut().attach(None);
        for (number, was_running) in numbers {
            if info.shells.contains(&number) {
                let key = self.shell_key(number);
                self.attach_remote_to(&key, Pane::Shell);
            } else if was_running {
                self.shell_exited(number, -1);
            }
        }
        self.apply_remote(info);
        if let Some(key) = self.active.borrow().clone()
            && self.tracker.borrow().status(&key).is_running()
        {
            self.attach_remote(&key);
        }
        self.request_refresh();
    }

    pub fn connection_lost(&self, reason: &str) {
        if let Some(remote) = self.host.remote() {
            *remote.link.lock().expect("link poisoned") = None;
            self.show_error("remote-lost", reason);
        }
    }

    /// Tells the agent that the user looks at a session.
    fn tell_seen(&self, key: &str) {
        if let Some(remote) = self.host.remote() {
            let request = ProtocolRequest::Seen {
                workspace: remote.agent_id.clone(),
                key: key.to_owned(),
            };
            remote.request(request, |_| {});
        }
    }

    fn start_remote(&self, key: &str, item: &Session) {
        let (Some(app), Some(remote)) = (self.app(), self.host.remote()) else {
            return;
        };
        let config = app.config();
        let size = self.view.borrow().grid_size();
        let request = ProtocolRequest::StartSession(StartSession {
            workspace: remote.agent_id.clone(),
            key: key.to_owned(),
            claude_id: item.claude_id.clone(),
            command: config.command.clone(),
            extra_args: config.extra_args.clone(),
            cols: size.cols,
            rows: size.rows,
        });
        let (id, key) = (self.id.clone(), key.to_owned());
        remote.request(request, move |result| {
            post(move |app| {
                let Some(ws) = app.workspaces.borrow().get(&id).cloned() else {
                    return;
                };
                match result {
                    Ok(_) => {
                        ws.start_error.borrow_mut().take();
                        ws.attach_remote(&key);
                    }
                    Err(error) => ws.fail_start(&key, error),
                }
            });
        });
    }

    /// Ctrl+V in a terminal: files copied in a file manager are pasted (in
    /// Claude's terminal), then as before.
    fn paste_clipboard(&self, pane: Pane) {
        let Some(app) = self.app() else { return };
        if pane == Pane::Claude {
            let files = app.with_clipboard(|clipboard| clipboard.get().file_list());
            if let Ok(Ok(files)) = files
                && !files.is_empty()
            {
                self.paste_files(files);
                return;
            }
        }
        self.paste_image(pane);
    }

    /// Types the paths of files for Claude. A remote session cannot reach
    /// this computer's files: they are sent to the agent, which keeps them in
    /// the workspace (`.repohive/pastes`), and their paths there are typed.
    fn paste_files(&self, files: Vec<PathBuf>) {
        use infrastructure::pastes;
        let Some(remote) = self.host.remote() else {
            let paths: Vec<String> = files
                .iter()
                .map(|file| pastes::for_prompt(&file.to_string_lossy()))
                .collect();
            self.pane_view(Pane::Claude)
                .borrow_mut()
                .paste(&format!("{} ", paths.join(" ")));
            return;
        };
        let Some(session) = self.active.borrow().clone() else {
            return;
        };
        if self.pasting.get() {
            return self.show_error("paste-busy", "");
        }
        if files.len() > pastes::MAX_FILES {
            return self.show_error("paste-too-many", &pastes::MAX_FILES.to_string());
        }
        let name_of = |path: &PathBuf| {
            path.file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.display().to_string())
        };
        let mut sizes = Vec::with_capacity(files.len());
        for file in &files {
            match std::fs::metadata(file) {
                Ok(metadata) if metadata.is_dir() => {
                    return self.show_error("paste-folder", &name_of(file));
                }
                Ok(metadata) if metadata.len() > pastes::MAX_FILE => {
                    let detail = format!("{} ({} MB)", name_of(file), pastes::MAX_FILE >> 20);
                    return self.show_error("paste-too-large", &detail);
                }
                Ok(metadata) => sizes.push(metadata.len()),
                Err(error) => {
                    return self.show_error("paste-file", &format!("{}: {error}", name_of(file)));
                }
            }
        }
        let total: u64 = sizes.iter().sum();
        if total > pastes::MAX_TOTAL {
            return self.show_error(
                "paste-too-large",
                &format!("{} MB", pastes::MAX_TOTAL >> 20),
            );
        }
        let workspace = remote.agent_id.clone();
        let Some(client) = remote.client() else {
            return self.show_error("paste-file", "not connected");
        };
        self.pasting.set(true);
        self.show_upload(&name_of(&files[0]), 0.0);
        let id = self.id.clone();
        std::thread::spawn(move || {
            let progress = |name: String, fraction: f32| {
                let id = id.clone();
                post(move |app| {
                    if let Some(ws) = app.workspaces.borrow().get(&id).cloned() {
                        ws.show_upload(&name, fraction);
                    }
                });
            };
            let mut done = 0u64;
            let mut paths = Vec::new();
            let mut result = Ok(());
            for (file, size) in files.iter().zip(&sizes) {
                let name = name_of(file);
                let stored = upload(&client, &workspace, &session, file, &name, *size, |sent| {
                    progress(name.clone(), (done + sent) as f32 / total.max(1) as f32)
                });
                match stored {
                    Ok(stored) => paths.push(pastes::for_prompt(&stored)),
                    Err(error) => {
                        result = Err(format!("{name}: {error}"));
                        break;
                    }
                }
                done += size;
                progress(name, done as f32 / total.max(1) as f32);
            }
            post(move |app| {
                let Some(ws) = app.workspaces.borrow().get(&id).cloned() else {
                    return;
                };
                ws.pasting.set(false);
                ws.show_upload("", 0.0);
                match result {
                    Ok(()) => ws
                        .pane_view(Pane::Claude)
                        .borrow_mut()
                        .paste(&format!("{} ", paths.join(" "))),
                    Err(error) => ws.show_error("paste-file", &error),
                }
            });
        });
    }

    /// The upload under way in the session header; an empty name hides it.
    fn show_upload(&self, name: &str, fraction: f32) {
        let text = if name.is_empty() {
            SharedString::new()
        } else {
            self.window
                .global::<Texts>()
                .invoke_pasting(name.into(), (fraction * 100.0).round() as i32)
        };
        self.window.set_paste_status(text);
        self.window.set_paste_progress(fraction);
    }

    /// The key that makes a local Claude Code read the clipboard: Ctrl+V, but
    /// on Windows (where terminals keep Ctrl+V for pasting text) it reads an
    /// image on Alt+V.
    fn local_paste_key(&self, pane: Pane) -> &'static [u8] {
        let image = cfg!(windows)
            && pane == Pane::Claude
            && self.app().is_some_and(|app| {
                app.with_clipboard(|clipboard| clipboard.get_image().is_ok())
                    .unwrap_or(false)
            });
        if image { b"\x1bv" } else { b"\x16" }
    }

    /// Ctrl+V in a remote terminal: an image in this computer's clipboard
    /// goes to the agent and its path is pasted for Claude Code; without an
    /// image the key goes through as usual.
    fn paste_image(&self, pane: Pane) {
        let (Some(app), Some(remote)) = (self.app(), self.host.remote()) else {
            self.pane_view(pane)
                .borrow_mut()
                .send(self.local_paste_key(pane));
            return;
        };
        let image = app.with_clipboard(|clipboard| {
            clipboard
                .get_image()
                .map(|image| (image.width, image.height, image.bytes.into_owned()))
        });
        let Ok(Ok((width, height, rgba))) = image else {
            self.pane_view(pane).borrow_mut().send(b"\x16");
            return;
        };
        let link = remote.link.clone();
        let id = self.id.clone();
        std::thread::spawn(move || {
            let result = crate::util::encode_png(width, height, &rgba);
            let finish = move |result: Result<String, String>| {
                post(move |app| {
                    let Some(ws) = app.workspaces.borrow().get(&id).cloned() else {
                        return;
                    };
                    match result {
                        Ok(path) => ws.pane_view(pane).borrow_mut().paste(&format!("{path} ")),
                        Err(error) => ws.show_error("paste-image", &error),
                    }
                });
            };
            let png = match result {
                Ok(png) => png,
                Err(error) => return finish(Err(error)),
            };
            use base64::Engine;
            let request = ProtocolRequest::SaveImage {
                png_base64: base64::engine::general_purpose::STANDARD.encode(png),
            };
            let client = link.lock().expect("link poisoned").clone();
            let Some(client) = client else {
                return finish(Err("not connected".to_owned()));
            };
            client.request(request, move |result| {
                finish(match result {
                    Ok(protocol::Response::Path { path }) => Ok(path),
                    Ok(other) => Err(format!("unexpected answer {other:?}")),
                    Err(error) => Err(error),
                })
            });
        });
    }

    /// Mirrors the terminal of a session that runs on the agent.
    fn attach_remote(&self, key: &str) {
        self.attach_remote_to(key, Pane::Claude);
    }

    /// Mirrors a terminal of the agent in one of the window's terminals.
    fn attach_remote_to(&self, key: &str, pane: Pane) {
        let Some(client) = self.host.remote().and_then(RemoteWorkspace::client) else {
            return;
        };
        let size = self.pane_view(pane).borrow().grid_size();
        let listener = Arc::new(Listener {
            workspace_id: self.id.clone(),
            outputs: self.outputs.clone(),
        });
        let (id, key) = (self.id.clone(), key.to_owned());
        std::thread::spawn(move || {
            let result = client.attach(&key, size, listener, Duration::from_secs(20));
            post(move |app| {
                let Some(ws) = app.workspaces.borrow().get(&id).cloned() else {
                    return;
                };
                match result {
                    Ok(terminal) if pane == Pane::Shell => {
                        if let Some(number) = ws.shell_of(&key) {
                            ws.shell_terminal_ready(number, terminal);
                        }
                    }
                    Ok(terminal) => {
                        ws.terminals
                            .borrow_mut()
                            .insert(key.clone(), terminal.clone());
                        if ws.active.borrow().as_deref() == Some(key.as_str()) {
                            ws.view.borrow_mut().attach(Some(terminal));
                        }
                    }
                    Err(error) => ws.show_error("remote-failed", &error),
                }
            });
        });
    }

    /// What the agent reports about the workspace.
    pub fn on_agent_event(&self, event: Event) {
        match event {
            Event::Session { key, state, .. } => {
                let before = self.tracker.borrow().state(&key).shown_status();
                self.tracker.borrow_mut().set_state(&key, state);
                if self.looking_at(&key) && self.tracker.borrow_mut().seen(&key, SystemTime::now())
                {
                    self.tell_seen(&key);
                }
                let after = self.tracker.borrow().state(&key).shown_status();
                if before != after {
                    self.announce(&key, before, after);
                }
                if matches!(after, Status::Exited(_)) {
                    self.view.borrow_mut().mark_dirty();
                }
                self.refresh_sessions();
            }
            Event::Tree { tree, .. } => {
                if self.sessions.replace_document(&tree) {
                    self.refresh_sessions();
                    self.rebuild_rows();
                }
            }
            Event::Hook {
                key,
                event_name,
                session_id,
                agent_id,
                tool_name,
                ..
            } => {
                let event = HookEvent {
                    key,
                    event_name,
                    session_id,
                    agent_id,
                    tool_name,
                    notification_type: String::new(),
                    prompt: String::new(),
                };
                self.after_hook(&event);
            }
            Event::Exited { key, code } => {
                if let Some(number) = self.shell_of(&key) {
                    self.shell_exited(number, code);
                }
            }
        }
    }

    /// Keeps the tree item on its conversation when Claude Code switches to
    /// a new session ID (/clear, fork).
    fn follow_claude_session(&self, event: &HookEvent) {
        if event.session_id.is_empty() || !event.agent_id.is_empty() {
            return;
        }
        if let Some(item) = self.sessions.find(&event.key)
            && item.claude_id != event.session_id
        {
            let _ = self.sessions.set_claude_id(&event.key, &event.session_id);
        }
    }

    /// Names the item after the title Claude Code gave the conversation,
    /// unless the user renamed it.
    fn follow_title(&self, key: &str) {
        let Some(item) = self.sessions.find(key) else {
            return;
        };
        let (id, key) = (self.id.clone(), key.to_owned());
        self.host.title(
            item.claude_id,
            Box::new(move |result| {
                let Ok(title) = result else { return };
                post(move |app| {
                    if let Some(ws) = app.workspaces.borrow().get(&id).cloned()
                        && let Ok(true) = ws.sessions.set_title(&key, &title)
                    {
                        ws.refresh_sessions();
                    }
                });
            }),
        );
    }

    pub fn on_status(&self, report: StatusReport) {
        let info = report.info();
        let changed = self.tracker.borrow_mut().info(&report.key, info);
        if changed && self.active.borrow().as_deref() == Some(report.key.as_str()) {
            self.refresh_sessions();
        }
    }

    // ---- git overview ----

    pub fn refresh_overview(&self) {
        let Some(app) = self.app() else { return };
        {
            let mut git = self.git.borrow_mut();
            if git.busy {
                git.again = true;
                return;
            }
            git.busy = true;
            git.last_refresh = Some(Instant::now());
        }
        self.window.set_git_busy(true);
        let config = app.config();
        let request = OverviewRequest {
            root: self.path.clone(),
            project_dir: self.project_dir.clone(),
            depth: config.scan_depth,
            skip_dirs: config.skip_dirs.clone(),
            show_ignored: config.show_ignored,
            ignored_excludes: config.ignored_excludes.clone(),
            sessions: self
                .sessions
                .tree()
                .into_iter()
                .map(|item| (item.key, item.claude_id))
                .collect(),
            work_log: self.tracker.borrow().work_log().clone(),
        };
        let id = self.id.clone();
        self.host.overview(
            request,
            Box::new(move |result| {
                post(move |app| {
                    if let Some(ws) = app.workspaces.borrow().get(&id).cloned() {
                        ws.overview_ready(result);
                    }
                });
            }),
        );
    }

    fn overview_ready(&self, result: Result<Overview, String>) {
        let again = {
            let mut git = self.git.borrow_mut();
            git.busy = false;
            std::mem::take(&mut git.again)
        };
        self.window.set_git_busy(false);
        match result {
            Ok(overview) => {
                let overview = Arc::new(overview);
                let texts = self.window.global::<Texts>();
                self.window.set_git_summary(texts.invoke_overview_summary(
                    overview.repos.len() as i32,
                    overview.changed_repos() as i32,
                    overview.duration.as_millis() as i32,
                ));
                self.window
                    .set_changed_repos(overview.changed_repos() as i32);
                let previous = self.git.borrow_mut().overview.replace(overview.clone());
                // Indices point into the old overview; keep a selection only
                // while it still names the same file.
                let same = |selection: Option<(usize, usize)>| {
                    let (repo, file) = selection?;
                    let old = previous.as_ref()?.repos.get(repo)?;
                    let new = overview.repos.get(repo)?;
                    (old.repo.path == new.repo.path
                        && old.changes.get(file).map(|c| &c.change.path)
                            == new.changes.get(file).map(|c| &c.change.path))
                    .then_some((repo, file))
                };
                {
                    let mut git = self.git.borrow_mut();
                    git.selected = same(git.selected);
                    git.side_selected = same(git.side_selected);
                }
                self.rebuild_rows();
                self.update_commit_repos();
                self.load_plan();
            }
            Err(error) => self.show_error("scan-failed", &error),
        }
        if again {
            self.refresh_overview();
        }
    }

    /// Asks for the plan of the active session, for the plan panel.
    fn load_plan(&self) {
        let claude_id = self
            .active
            .borrow()
            .as_deref()
            .and_then(|key| self.sessions.find(key))
            .map(|item| item.claude_id)
            .unwrap_or_default();
        if claude_id.is_empty() {
            self.show_plan(String::new(), None);
            return;
        }
        let id = self.id.clone();
        self.host.plan(
            claude_id.clone(),
            Box::new(move |result| {
                post(move |app| {
                    if let Some(ws) = app.workspaces.borrow().get(&id).cloned() {
                        // An agent that does not know the request has no plan to show.
                        ws.show_plan(claude_id, result.ok().flatten());
                    }
                });
            }),
        );
    }

    /// Takes a plan read for a conversation: remembers the version before
    /// when it changed, and shows it if the conversation is in front.
    fn show_plan(&self, claude_id: String, plan: Option<claude::Plan>) {
        let changed = {
            let mut plans = self.plans.borrow_mut();
            let entry = plans.entry(claude_id.clone()).or_default();
            if entry.plan == plan {
                false
            } else {
                match (&entry.plan, &plan) {
                    (Some(old), Some(new)) if old.text != new.text => {
                        let fresh =
                            plan::is_new(&plan::blocks(&old.text), &plan::blocks(&new.text));
                        entry.previous = (!fresh).then(|| old.text.clone());
                        entry.fresh = fresh;
                        entry.updated = Some(chrono::Local::now());
                        entry.unseen = !self.window.get_plan_visible();
                    }
                    (None, Some(_)) | (Some(_), None) => {
                        entry.previous = None;
                        entry.fresh = false;
                        entry.updated = None;
                    }
                    _ => {}
                }
                entry.plan = plan;
                true
            }
        };
        let active = self
            .active
            .borrow()
            .as_deref()
            .and_then(|key| self.sessions.find(key))
            .map(|item| item.claude_id)
            .unwrap_or_default();
        if active == claude_id && (changed || *self.plan_shown.borrow() != claude_id) {
            self.render_plan(&claude_id);
        }
    }

    /// Fills the plan button and panel with a conversation's plan.
    fn render_plan(&self, claude_id: &str) {
        *self.plan_shown.borrow_mut() = claude_id.to_owned();
        let plans = self.plans.borrow();
        let entry = plans.get(claude_id);
        let Some(plan) = entry.and_then(|entry| entry.plan.as_ref()) else {
            self.window.set_plan_name("".into());
            self.window.set_plan_text("".into());
            self.window.set_plan_document(Default::default());
            self.window.set_plan_updated("".into());
            self.window.set_plan_marks(false);
            self.window.set_plan_dot(false);
            self.window.set_plan_visible(false);
            return;
        };
        let entry = entry.expect("entry with a plan");
        let name = plan.path.rsplit(['/', '\\']).next().unwrap_or_default();
        let current = plan::blocks(&plan.text);
        let marked = match &entry.previous {
            Some(previous) => plan::compare(&plan::blocks(previous), &current),
            None => current
                .into_iter()
                .map(|block| (block, plan::Change::Same))
                .collect(),
        };
        let theme = self.window.global::<crate::Theme>();
        let hex = |color: slint::Color| {
            format!(
                "#{:02x}{:02x}{:02x}",
                color.red(),
                color.green(),
                color.blue()
            )
        };
        let colors = plan::Colors {
            heading: hex(theme.get_accent()),
            muted: hex(theme.get_text_muted()),
            added: hex(theme.get_success()),
            removed: hex(theme.get_danger()),
        };
        let document = slint::StyledText::from_markdown(&plan::document(&marked, &colors))
            .unwrap_or_else(|_| slint::StyledText::from_plain_text(&plan.text));
        let updated = entry
            .updated
            .map(|time| {
                let time = time.format("%H:%M").to_string().into();
                let texts = self.window.global::<Texts>();
                if entry.fresh {
                    texts.invoke_plan_new(time)
                } else {
                    texts.invoke_plan_updated(time)
                }
            })
            .unwrap_or_default();
        self.window.set_plan_name(name.into());
        // Unchanged text keeps the selection of the Markdown view.
        if self.window.get_plan_text().as_str() != plan.text {
            self.window.set_plan_text(plan.text.as_str().into());
        }
        self.window.set_plan_document(document);
        self.window.set_plan_updated(updated);
        self.window.set_plan_marks(entry.previous.is_some());
        self.window.set_plan_dot(entry.unseen);
    }

    /// The plan panel shows the plan: its changes are no longer unseen.
    fn plan_looked_at(&self) {
        let shown = self.plan_shown.borrow().clone();
        if let Some(entry) = self.plans.borrow_mut().get_mut(&shown) {
            entry.unseen = false;
        }
        self.window.set_plan_dot(false);
    }

    fn hide_plan_marks(&self) {
        let shown = self.plan_shown.borrow().clone();
        if let Some(entry) = self.plans.borrow_mut().get_mut(&shown) {
            entry.previous = None;
        }
        self.render_plan(&shown);
    }

    fn shown_plan(&self) -> Option<claude::Plan> {
        let shown = self.plan_shown.borrow().clone();
        self.plans
            .borrow()
            .get(&shown)
            .and_then(|entry| entry.plan.clone())
    }

    fn copy_plan(&self) {
        let Some(app) = self.app() else { return };
        let Some(plan) = self.shown_plan() else {
            return;
        };
        if let Err(error) = app.with_clipboard(|clipboard| clipboard.set_text(plan.text)) {
            self.show_error("clipboard", &error);
        }
    }

    fn save_plan(&self) {
        let Some(plan) = self.shown_plan() else {
            return;
        };
        let name = plan
            .path
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or("plan.md")
            .to_owned();
        let dialog = rfd::FileDialog::new()
            .set_title("RepoHive")
            .set_file_name(name)
            .add_filter("Markdown", &["md"]);
        if let Some(target) = dialog.save_file()
            && let Err(error) = std::fs::write(&target, plan.text)
        {
            self.show_error("plan-save-failed", &error.to_string());
        }
    }

    /// Shows or hides the files of a repository.
    fn toggle_repo(&self, repo_index: i32, side: bool) {
        let path = self
            .git
            .borrow()
            .overview
            .as_ref()
            .and_then(|overview| overview.repos.get(repo_index.max(0) as usize))
            .map(|repo| repo.repo.path.clone());
        let Some(path) = path else { return };
        {
            let mut git = self.git.borrow_mut();
            if side {
                let key = git::slash_path(&path);
                if !git.side_collapsed.remove(&key) {
                    git.side_collapsed.insert(key);
                }
            } else if !git.expanded.remove(&path) {
                git.expanded.insert(path);
            }
        }
        self.rebuild_rows();
    }

    fn rebuild_rows(&self) {
        let git = self.git.borrow();
        let Some(overview) = git.overview.clone() else {
            return;
        };
        let names = self.names();
        let tree = self.sessions.tree();
        let filter_key = git
            .filter
            .checked_sub(1)
            .and_then(|index| tree.get(index))
            .map(|item| item.key.clone());
        let root_label = App::root_label(&self.window);
        let rows = overview::rows(
            &overview,
            &RowFilter {
                session: filter_key.as_deref(),
                only_changed: git.only_changed,
                selected: git.selected,
                names: &names,
                root_label: root_label.clone(),
                // A session filter shows few files; show them all.
                expanded: if filter_key.is_some() {
                    None
                } else {
                    Some(&git.expanded)
                },
                search: &git.git_search,
            },
        );
        let texts = self.window.global::<Texts>();
        let empty = if git.git_search.is_empty() {
            texts.invoke_overview_empty(git.only_changed, filter_key.is_some())
        } else {
            texts.invoke_search_empty()
        };
        self.window.set_git_empty(empty);
        set_vec_model(self.window.get_git_rows(), rows, |model| {
            self.window.set_git_rows(model)
        });

        let active = self.active.borrow().clone();
        let side_rows = match active.as_deref() {
            Some(key) => overview::session_tree(
                &overview,
                key,
                git.side_selected,
                &git.side_collapsed,
                root_label,
            ),
            None => Vec::new(),
        };
        let count: i32 = side_rows
            .iter()
            .filter(|row| row.row_kind == "repo")
            .map(|row| row.change_count)
            .sum();
        self.window.set_side_change_count(count);
        set_vec_model(self.window.get_side_rows(), side_rows, |model| {
            self.window.set_side_rows(model)
        });
    }

    /// Commits to push in the repository of the commits tab.
    fn update_side_ahead(&self) {
        let git = self.git.borrow();
        let ahead = git
            .overview
            .as_ref()
            .zip(git.commit_repo.as_ref())
            .and_then(|(overview, path)| overview.repos.iter().find(|repo| repo.repo.path == *path))
            .map_or(0, |repo| repo.ahead as i32);
        self.window.set_side_ahead(ahead);
    }

    fn load_diff(&self, repo_index: usize, file_index: usize) {
        let Some(overview) = self.git.borrow().overview.clone() else {
            return;
        };
        let Some(repo) = overview.repos.get(repo_index) else {
            return;
        };
        let Some(change) = repo.changes.get(file_index) else {
            return;
        };
        let title = if repo.repo.rel.is_empty() {
            change.change.path.clone()
        } else {
            format!("{}/{}", repo.repo.rel, change.change.path)
        };
        let status: SharedString = change.change.status.code().into();
        self.window.set_diff_title(title.into());
        self.window.set_diff_subtitle(status);
        let repo_path = repo.repo.path.clone();
        let file = change.change.clone();
        let has_head = repo.has_head;
        let id = self.id.clone();
        let status = file.status;
        self.host.diff(
            repo_path,
            file,
            has_head,
            Box::new(move |result| {
                post(move |app| {
                    if let Some(ws) = app.workspaces.borrow().get(&id).cloned() {
                        ws.diff_ready(result, status);
                    }
                });
            }),
        );
    }

    fn diff_ready(&self, result: Result<DiffResult, String>, status: ChangeStatus) {
        let texts = self.window.global::<Texts>();
        let (rows, note) = match result {
            Ok(diff) => {
                let rows: Vec<DiffRow> = diff
                    .lines
                    .iter()
                    .map(|line| DiffRow {
                        kind: line.kind.code().into(),
                        text: line.text.replace('\t', "    ").into(),
                        old: line
                            .old_number
                            .map(|n| n.to_string())
                            .unwrap_or_default()
                            .into(),
                        new: line
                            .new_number
                            .map(|n| n.to_string())
                            .unwrap_or_default()
                            .into(),
                    })
                    .collect();
                let note = match diff.note {
                    Some(DiffNote::Binary) => texts.invoke_diff_note("binary".into(), "".into()),
                    Some(DiffNote::TooLarge(size)) => texts
                        .invoke_diff_note("too-large".into(), format!("{} kB", size / 1024).into()),
                    Some(DiffNote::Truncated) => {
                        texts.invoke_diff_note("truncated".into(), "".into())
                    }
                    Some(DiffNote::Directory) => {
                        texts.invoke_diff_note("directory".into(), "".into())
                    }
                    Some(DiffNote::Empty) if status != ChangeStatus::Deleted => {
                        texts.invoke_diff_note("empty".into(), "".into())
                    }
                    _ => SharedString::new(),
                };
                (rows, note)
            }
            Err(error) => (
                Vec::new(),
                texts.invoke_error("git-failed".into(), error.into()),
            ),
        };
        self.window
            .set_diff_rows(ModelRc::new(VecModel::from(rows)));
        self.window.set_diff_note(note);
    }

    /// The repositories offered in the commits tab: those the active session
    /// changed first, then the rest.
    fn update_commit_repos(&self) {
        let Some(overview) = self.git.borrow().overview.clone() else {
            return;
        };
        let active = self.active.borrow().clone();
        let touched = |repo: &overview::RepoView| {
            active.as_deref().is_some_and(|key| {
                repo.changes
                    .iter()
                    .any(|change| change.sessions.iter().any(|owner| owner == key))
            })
        };
        let mut repos: Vec<&overview::RepoView> = overview.repos.iter().collect();
        // The session's repositories first, then changed nested ones, the
        // workspace root after them.
        repos.sort_by_key(|repo| {
            (
                !touched(repo),
                repo.changes.is_empty(),
                repo.repo.rel.is_empty(),
                repo.repo.rel.clone(),
            )
        });
        let root_label = App::root_label(&self.window);
        let choices: Vec<RepoChoice> = repos
            .iter()
            .map(|repo| {
                let (name, folder) = match repo.repo.rel.rsplit_once('/') {
                    _ if repo.repo.rel.is_empty() => (root_label.to_string(), String::new()),
                    Some((folder, name)) => (name.to_owned(), format!("{folder}/")),
                    None => (repo.repo.rel.clone(), String::new()),
                };
                RepoChoice {
                    name: name.into(),
                    folder: folder.into(),
                    changes: repo.changes.len() as i32,
                    touched: touched(repo),
                    shown: true,
                }
            })
            .collect();
        let paths: Vec<PathBuf> = repos.iter().map(|repo| repo.repo.path.clone()).collect();
        let selected = {
            let mut git = self.git.borrow_mut();
            if git.commit_repo.is_none()
                && let Some(key) = active.as_deref()
            {
                git.commit_repo = git.commit_repo_by_session.get(key).cloned();
            }
            if git
                .commit_repo
                .as_ref()
                .is_none_or(|path| !paths.contains(path))
            {
                git.commit_repo = paths.first().cloned();
            }
            git.commit_repos = paths.clone();
            git.commit_repo.clone()
        };
        let index = selected
            .and_then(|path| paths.iter().position(|item| *item == path))
            .unwrap_or(0);
        let search = self.git.borrow().commit_search.clone();
        self.show_repo_choices(choices, &search);
        if self.window.get_commit_repo_index() != index as i32 {
            self.window.set_commit_repo_index(index as i32);
        }
        self.update_side_ahead();
        if self.window.get_side_tab() == 1 {
            self.load_commits();
        }
    }

    /// Marks which repositories of the picker match the search text.
    fn show_repo_choices(&self, mut choices: Vec<RepoChoice>, search: &str) {
        let words: Vec<String> = search.split_whitespace().map(str::to_lowercase).collect();
        for choice in &mut choices {
            let text = format!("{} {}", choice.folder, choice.name).to_lowercase();
            choice.shown = words.iter().all(|word| text.contains(word.as_str()));
        }
        let first = choices.iter().position(|choice| choice.shown);
        self.window
            .set_commit_first_shown(first.map(|index| index as i32).unwrap_or(-1));
        set_vec_model(self.window.get_commit_repos(), choices, |model| {
            self.window.set_commit_repos(model)
        });
    }

    fn load_commits(&self) {
        let texts = self.window.global::<Texts>();
        let Some(overview) = self.git.borrow().overview.clone() else {
            self.window
                .set_commits_empty(texts.invoke_commits_empty("loading".into(), "".into()));
            return;
        };
        let Some(path) = self.git.borrow().commit_repo.clone() else {
            return;
        };
        let Some(repo) = overview.repos.iter().find(|repo| repo.repo.path == path) else {
            return;
        };
        if !repo.has_head {
            self.git.borrow_mut().commits_shown = None;
            self.window.set_commits(ModelRc::default());
            self.window
                .set_commits_empty(texts.invoke_commits_empty("no-head".into(), "".into()));
            return;
        }
        let branch = self.git.borrow().branch_by_repo.get(&path).cloned();
        let key = (path.clone(), branch.clone());
        // Another repository or branch: clear the list while it loads. The
        // same one keeps its rows until the new history arrives.
        let same = self
            .git
            .borrow()
            .commits_shown
            .as_ref()
            .is_some_and(|(shown, _)| *shown == key);
        if !same {
            self.git.borrow_mut().commits_shown = None;
            self.window.set_commits(ModelRc::default());
            self.window
                .set_commits_empty(texts.invoke_commits_empty("loading".into(), "".into()));
        }
        let has_upstream = repo.has_upstream;
        let id = self.id.clone();
        let head_branch = repo.branch.clone().unwrap_or_default();
        self.host.commits(
            path.clone(),
            branch,
            has_upstream,
            Box::new(move |result| {
                post(move |app| {
                    if let Some(ws) = app.workspaces.borrow().get(&id).cloned() {
                        let result = result.map(|(branches, log)| {
                            ws.branches_ready(&path, &head_branch, branches);
                            log
                        });
                        ws.commits_ready(key, result);
                    }
                });
            }),
        );
    }

    /// Fills the branch selector: HEAD first, then local and remote branches.
    fn branches_ready(&self, path: &PathBuf, head_branch: &str, branches: git::Branches) {
        if self.git.borrow().commit_repo.as_ref() != Some(path) {
            return;
        }
        let texts = self.window.global::<Texts>();
        let mut refs: Vec<Option<String>> = vec![None];
        refs.extend(branches.local.into_iter().map(Some));
        refs.extend(branches.remote.into_iter().map(Some));
        let labels: Vec<SharedString> = refs
            .iter()
            .map(|branch| match branch {
                None => texts.invoke_head_branch(head_branch.into()),
                Some(name) => name.clone().into(),
            })
            .collect();
        let chosen = self.git.borrow().branch_by_repo.get(path).cloned();
        let index = refs
            .iter()
            .position(|branch| *branch == chosen)
            .unwrap_or(0);
        if index == 0 && chosen.is_some() {
            // The chosen branch is gone; back to HEAD.
            self.git.borrow_mut().branch_by_repo.remove(path);
        }
        self.git.borrow_mut().commit_branches = refs;
        // A new model, so that the closed selector shows the new label even
        // when the selected index stays the same.
        let unchanged = self
            .window
            .get_commit_branches()
            .iter()
            .eq(labels.iter().cloned())
            && self.window.get_commit_branch_index() == index as i32;
        if !unchanged {
            self.window
                .set_commit_branches(ModelRc::new(VecModel::from(labels)));
            self.window.set_commit_branch_index(index as i32);
        }
    }

    fn commits_ready(&self, key: (PathBuf, Option<String>), result: Result<CommitLog, String>) {
        let current = (
            self.git.borrow().commit_repo.clone(),
            self.git.borrow().branch_by_repo.get(&key.0).cloned(),
        );
        if current.0.as_ref() != Some(&key.0) || current.1 != key.1 {
            // The user chose another repository or branch meanwhile.
            return;
        }
        let texts = self.window.global::<Texts>();
        match result {
            Ok(log) => {
                let fingerprint: String = log
                    .commits
                    .iter()
                    .map(|commit| format!("{}{:?}{}\n", commit.hash, commit.place, commit.refs))
                    .collect();
                let unchanged = self
                    .git
                    .borrow()
                    .commits_shown
                    .as_ref()
                    .is_some_and(|(shown, old)| *shown == key && *old == fingerprint);
                if unchanged {
                    return;
                }
                self.git.borrow_mut().commits_shown = Some((key, fingerprint));
                // One width for all rows keeps the subjects aligned.
                let lanes = log.graph.iter().map(|row| row.width).max().unwrap_or(1) as i32;
                let rows: Vec<CommitRow> = log
                    .commits
                    .iter()
                    .zip(log.graph.iter())
                    .map(|(commit, row)| CommitRow {
                        short: commit.hash.chars().take(8).collect::<String>().into(),
                        subject: commit.subject.clone().into(),
                        author: commit.author.clone().into(),
                        date: util::format_unix(commit.time).into(),
                        refs: commit.refs.clone().into(),
                        place: match commit.place {
                            CommitPlace::Local => "local",
                            CommitPlace::Remote => "remote",
                            CommitPlace::Shared => "shared",
                        }
                        .into(),
                        graph_lanes: lanes,
                        node_column: row.column as i32,
                        segments: ModelRc::new(VecModel::from(graph_segments(row))),
                    })
                    .collect();
                set_vec_model(self.window.get_commits(), rows, |model| {
                    self.window.set_commits(model)
                });
                self.window
                    .set_commits_empty(texts.invoke_commits_empty("".into(), "".into()));
            }
            Err(error) => {
                self.git.borrow_mut().commits_shown = None;
                self.window.set_commits(ModelRc::default());
                self.window
                    .set_commits_empty(texts.invoke_commits_empty("error".into(), error.into()));
            }
        }
    }

    // ---- hidden sessions ----

    fn open_hidden(&self) {
        self.window.set_hidden_query(SharedString::new());
        self.window.set_hidden_error(SharedString::new());
        self.window.set_hidden_visible(true);
        let id = self.id.clone();
        self.host.transcripts(Box::new(move |result| {
            post(move |app| {
                if let Some(ws) = app.workspaces.borrow().get(&id).cloned() {
                    ws.hidden_ready(result);
                }
            });
        }));
    }

    fn hidden_ready(&self, result: Result<Vec<claude::TranscriptSummary>, String>) {
        match result {
            Ok(transcripts) => {
                *self.transcripts.borrow_mut() = transcripts.clone();
                let in_tree: HashSet<String> = self
                    .sessions
                    .tree()
                    .into_iter()
                    .map(|item| item.claude_id)
                    .collect();
                let items: Vec<HiddenItem> = transcripts
                    .into_iter()
                    .filter(|transcript| !in_tree.contains(&transcript.id))
                    .map(|transcript| {
                        let stored = self.sessions.hidden_name(&transcript.id);
                        let name = match stored {
                            Some(name) if name != DEFAULT_NAME && !name.is_empty() => name,
                            _ => transcript.title.clone(),
                        };
                        HiddenItem {
                            id: transcript.id.clone().into(),
                            short_id: short_id(&transcript.id).into(),
                            name: name.into(),
                            first_message: truncate(&transcript.first_message, 200).into(),
                            modified: util::format_system_time(transcript.modified).into(),
                        }
                    })
                    .collect();
                *self.hidden_all.borrow_mut() = items;
                self.filter_hidden(&self.window.get_hidden_query());
            }
            Err(error) => {
                let text = self
                    .window
                    .global::<Texts>()
                    .invoke_error("hidden-failed".into(), error.into());
                self.window.set_hidden_error(text);
            }
        }
    }

    fn filter_hidden(&self, query: &str) {
        let query = query.trim().to_lowercase();
        let items: Vec<HiddenItem> = self
            .hidden_all
            .borrow()
            .iter()
            .filter(|item| {
                query.is_empty()
                    || item.name.to_lowercase().contains(&query)
                    || item.first_message.to_lowercase().contains(&query)
            })
            .cloned()
            .collect();
        self.window
            .set_hidden_items(ModelRc::new(VecModel::from(items)));
    }

    /// Returns a hidden conversation to the tree and resumes it.
    fn restore(&self, claude_id: &str) {
        let Some(summary) = self
            .transcripts
            .borrow()
            .iter()
            .find(|item| item.id == claude_id)
            .cloned()
        else {
            self.show_error("transcript-missing", "");
            return;
        };
        let stored = self
            .sessions
            .hidden_name(claude_id)
            .filter(|name| name != DEFAULT_NAME && !name.is_empty());
        let title = summary.title.clone();
        let renamed = stored
            .as_ref()
            .is_some_and(|name| !title.is_empty() && *name != title);
        let name = stored.unwrap_or_else(|| {
            if !title.is_empty() {
                return title.clone();
            }
            let first = summary.first_message.clone();
            if first.is_empty() {
                format!("Session {}", short_id(claude_id))
            } else {
                truncate(&first, 60)
            }
        });
        let key = uuid::Uuid::new_v4().to_string();
        let session = Session {
            key: key.clone(),
            claude_id: claude_id.to_owned(),
            name,
            renamed,
        };
        if let Err(error) = self.sessions.add(session) {
            self.show_error("save-failed", &error.to_string());
            return;
        }
        self.window.set_hidden_visible(false);
        self.select(&key, true);
    }
}

/// Minutes a running session has been in its status; -1 when not known.
fn minutes_in(session: &domain::tracker::SessionState, now: i64) -> i32 {
    if session.shown_status().is_running() && session.changed_at > 0 {
        ((now - session.changed_at).max(0) / 60_000) as i32
    } else {
        -1
    }
}

/// Order of the quick switcher: what waits for the user first.
fn attention_rank(status: Status) -> u8 {
    match status {
        Status::NeedsInput => 0,
        Status::DoneInBackground => 1,
        Status::Working => 2,
        Status::Idle => 3,
        Status::NotStarted => 4,
        Status::Exited(_) => 5,
    }
}

fn exit_code(status: Status) -> i32 {
    match status {
        Status::Exited(code) => code,
        _ => 0,
    }
}

/// Path commands of one graph row in a viewbox of 10 units per lane and 27
/// per row, one path per lane color.
fn graph_segments(row: &GraphRow) -> Vec<GraphSegment> {
    let y = |anchor: Anchor| match anchor {
        Anchor::Top => 0.0,
        Anchor::Middle => 13.5,
        Anchor::Bottom => 27.0,
    };
    let mut by_lane: HashMap<usize, String> = HashMap::new();
    for segment in &row.segments {
        let commands = by_lane.entry(segment.lane % LANE_COLORS.len()).or_default();
        commands.push_str(&format!(
            "M {} {} L {} {} ",
            segment.from.0 * 10 + 5,
            y(segment.from.1),
            segment.to.0 * 10 + 5,
            y(segment.to.1)
        ));
    }
    let mut segments: Vec<(usize, String)> = by_lane.into_iter().collect();
    segments.sort_by_key(|(lane, _)| *lane);
    segments
        .into_iter()
        .map(|(lane, commands)| GraphSegment {
            commands: commands.trim_end().into(),
            tint: util::parse_color(LANE_COLORS[lane]),
        })
        .collect()
}

/// Sends a file to the agent in pieces; returns its path in the workspace.
/// `sent` is told how much went out. Not for the UI thread.
fn upload(
    client: &RemoteClient,
    workspace: &str,
    session: &str,
    file: &std::path::Path,
    name: &str,
    size: u64,
    sent: impl Fn(u64),
) -> Result<String, String> {
    use base64::Engine;
    use std::io::Read;
    const WAIT: Duration = Duration::from_secs(60);
    let mut source = std::fs::File::open(file).map_err(|error| error.to_string())?;
    let id = match client.call(
        protocol::Request::UploadBegin {
            workspace: workspace.to_owned(),
            key: session.to_owned(),
            name: name.to_owned(),
            size,
        },
        WAIT,
    )? {
        protocol::Response::Upload { id } => id,
        other => return Err(format!("unexpected answer {other:?}")),
    };
    let mut buffer = vec![0u8; infrastructure::pastes::CHUNK];
    let mut total = 0u64;
    loop {
        let read = source
            .read(&mut buffer)
            .map_err(|error| error.to_string())?;
        if read == 0 {
            break;
        }
        total += read as u64;
        if total > size {
            return Err("the file grew while it was sent".to_owned());
        }
        client.call(
            protocol::Request::UploadChunk {
                id,
                data_base64: base64::engine::general_purpose::STANDARD.encode(&buffer[..read]),
            },
            WAIT,
        )?;
        sent(total);
    }
    match client.call(protocol::Request::UploadEnd { id }, WAIT)? {
        protocol::Response::Path { path } => Ok(path),
        other => Err(format!("unexpected answer {other:?}")),
    }
}
