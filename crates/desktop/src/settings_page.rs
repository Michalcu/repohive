//! The settings page of workspace windows and of the start screen. Every
//! change goes to the configuration at once; saving it and applying it to
//! the windows waits until typing pauses.

use std::rc::{Rc, Weak};
use std::time::Duration;

use domain::workspace::{COLORS, color_of, workspace_id};
use infrastructure::store::{Config, UpdateSource};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::app::App;
use crate::keymap::{self, ACTIONS, Group, Keymap};
use crate::terminal::input::Modifiers;
use crate::{SettingsData, SettingsFlags, SettingsState, ShortcutRow, Texts, util};

/// Where a settings page is shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Page {
    Home,
    /// A workspace window, by workspace id.
    Workspace(String),
}

/// The items of the page by section, for the search.
const ITEMS: &[(&str, &[&str])] = &[
    (
        "general",
        &["language", "accent", "font-size", "notifications"],
    ),
    ("claude", &["command", "extra-args"]),
    (
        "terminal",
        &["terminal-font", "terminal-font-size", "scroll-speed"],
    ),
    ("keys", &["shortcuts"]),
    (
        "git",
        &[
            "scan-depth",
            "skip-dirs",
            "show-ignored",
            "ignored-excludes",
        ],
    ),
    ("updates", &["update-source", "update-server"]),
    ("workspace", &["color", "server"]),
    ("about", &["about"]),
];

/// Saving and applying waits this long after the last change.
const SAVE_DELAY: Duration = Duration::from_millis(400);

thread_local! {
    static SAVE_TIMER: slint::Timer = slint::Timer::default();
}

/// Runs `action` with the page's globals, if the window exists.
fn with_state<R>(
    app: &App,
    page: &Page,
    action: impl FnOnce(SettingsState<'_>, Texts<'_>) -> R,
) -> Option<R> {
    match page {
        Page::Home => {
            let home = app.home.borrow();
            let home = home.as_ref()?;
            Some(action(home.global(), home.global()))
        }
        Page::Workspace(id) => {
            let workspace = app.workspaces.borrow().get(id)?.clone();
            let window = workspace.window();
            Some(action(window.global(), window.global()))
        }
    }
}

fn is_shown(app: &App, page: &Page) -> bool {
    match page {
        Page::Home => app
            .home
            .borrow()
            .as_ref()
            .is_some_and(|home| home.get_settings_visible()),
        Page::Workspace(id) => app
            .workspaces
            .borrow()
            .get(id)
            .is_some_and(|workspace| workspace.window().get_page() == "settings"),
    }
}

fn strings(items: &[String]) -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from(
        items
            .iter()
            .map(|item| SharedString::from(item.as_str()))
            .collect::<Vec<_>>(),
    ))
}

fn flags(of: impl Fn(&str) -> bool) -> SettingsFlags {
    SettingsFlags {
        language: of("language"),
        accent: of("accent"),
        font_size: of("font-size"),
        notifications: of("notifications"),
        command: of("command"),
        extra_args: of("extra-args"),
        terminal_font: of("terminal-font"),
        terminal_font_size: of("terminal-font-size"),
        scroll_speed: of("scroll-speed"),
        shortcuts: of("shortcuts"),
        scan_depth: of("scan-depth"),
        skip_dirs: of("skip-dirs"),
        show_ignored: of("show-ignored"),
        ignored_excludes: of("ignored-excludes"),
        update_source: of("update-source"),
        update_server: of("update-server"),
        color: of("color"),
        server: of("server"),
        about: of("about"),
    }
}

fn data_of(config: &Config) -> SettingsData {
    SettingsData {
        command: config.command.clone().into(),
        extra_args: strings(&config.extra_args),
        scan_depth: config.scan_depth as i32,
        skip_dirs: strings(&config.skip_dirs),
        show_ignored: config.show_ignored,
        ignored_excludes: strings(&config.ignored_excludes),
        scroll_speed: config.scroll_speed.round() as i32,
        font_size: config.font_size as i32,
        terminal_font_size: config.terminal_font_size as i32,
        terminal_font: config.terminal_font.clone().into(),
        language: match config.language.as_str() {
            "en" => 1,
            "cs" => 2,
            _ => 0,
        },
        update_source: match config.update_source {
            Some(UpdateSource::Server) => 1,
            Some(UpdateSource::Off) => 2,
            _ => 0,
        },
        update_server: config.update_server.clone().into(),
        notifications: config.notifications,
    }
}

/// Puts the page's values into the configuration (lists are changed by
/// their own callbacks).
fn apply_data(config: &mut Config, data: &SettingsData) {
    config.command = data.command.to_string();
    config.scan_depth = data.scan_depth.max(1) as u32;
    config.show_ignored = data.show_ignored;
    config.scroll_speed = data.scroll_speed as f32;
    config.font_size = data.font_size.max(0) as u32;
    config.terminal_font_size = data.terminal_font_size.max(0) as u32;
    config.terminal_font = data.terminal_font.trim().to_owned();
    config.language = match data.language {
        1 => "en".to_owned(),
        2 => "cs".to_owned(),
        _ => String::new(),
    };
    config.notifications = data.notifications;
    config.update_server = data.update_server.trim().to_owned();
    config.update_source = Some(match data.update_source {
        1 => UpdateSource::Server,
        2 => UpdateSource::Off,
        _ => UpdateSource::Github,
    });
}

/// Whether an item differs from its default.
fn modified(config: &Config, item: &str) -> bool {
    let default = Config::default();
    match item {
        "language" => config.language != default.language,
        "accent" => config.accent != default.accent,
        "font-size" => config.font_size != default.font_size,
        "notifications" => config.notifications != default.notifications,
        "command" => config.command.trim() != default.command,
        "extra-args" => config.extra_args != default.extra_args,
        "terminal-font" => config.terminal_font != default.terminal_font,
        "terminal-font-size" => config.terminal_font_size != default.terminal_font_size,
        "scroll-speed" => config.scroll_speed.round() != default.scroll_speed,
        "shortcuts" => !keymap::changed(&Keymap::new(&config.shortcuts)).is_empty(),
        "scan-depth" => config.scan_depth != default.scan_depth,
        "skip-dirs" => config.skip_dirs != default.skip_dirs,
        "show-ignored" => config.show_ignored != default.show_ignored,
        "ignored-excludes" => config.ignored_excludes != default.ignored_excludes,
        "update-source" => config.update_source != default.update_source,
        "update-server" => config.update_server != default.update_server,
        _ => false,
    }
}

fn reset(config: &mut Config, item: &str) {
    let default = Config::default();
    match item {
        "language" => config.language = default.language,
        "accent" => config.accent = default.accent,
        "font-size" => config.font_size = default.font_size,
        "notifications" => config.notifications = default.notifications,
        "command" => config.command = default.command,
        "extra-args" => config.extra_args = default.extra_args,
        "terminal-font" => config.terminal_font = default.terminal_font,
        "terminal-font-size" => config.terminal_font_size = default.terminal_font_size,
        "scroll-speed" => config.scroll_speed = default.scroll_speed,
        "scan-depth" => config.scan_depth = default.scan_depth,
        "skip-dirs" => config.skip_dirs = default.skip_dirs,
        "show-ignored" => config.show_ignored = default.show_ignored,
        "ignored-excludes" => config.ignored_excludes = default.ignored_excludes,
        "update-source" => config.update_source = default.update_source,
        "update-server" => config.update_server = default.update_server,
        _ => {
            if let Some(id) = item.strip_prefix("shortcut:") {
                config.shortcuts.remove(id);
            }
        }
    }
}

/// The parts a text added to a list stands for: arguments split at spaces,
/// names and patterns at commas or spaces.
fn list_parts(list: &str, text: &str) -> Vec<String> {
    let parts: Vec<&str> = if list == "extra-args" {
        text.split_whitespace().collect()
    } else {
        text.split(|ch: char| ch == ',' || ch.is_whitespace())
            .collect()
    };
    parts
        .into_iter()
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(str::to_owned)
        .collect()
}

fn list_mut<'a>(config: &'a mut Config, list: &str) -> Option<&'a mut Vec<String>> {
    match list {
        "extra-args" => Some(&mut config.extra_args),
        "skip-dirs" => Some(&mut config.skip_dirs),
        "ignored-excludes" => Some(&mut config.ignored_excludes),
        _ => None,
    }
}

fn group_id(group: Group) -> &'static str {
    match group {
        Group::Window => "window",
        Group::Terminal => "terminal",
    }
}

/// Shows the page: everything from the configuration, without a search or
/// a key being recorded.
pub fn open(app: &Rc<App>, page: &Page) {
    open_at(app, page, "general");
}

/// Shows the page at a section.
pub fn open_at(app: &Rc<App>, page: &Page, section: &str) {
    with_state(app, page, |state, _| {
        state.set_search(SharedString::new());
        state.set_capture_id(SharedString::new());
        state.set_capture_error(SharedString::new());
        state.set_report_path(SharedString::new());
        state.set_section(SharedString::from(section));
    });
    fill(app, page, true);
}

/// Shows the configuration on a page; `data` also replaces the values in
/// its fields (not while the user types in them).
fn fill(app: &Rc<App>, page: &Page, data: bool) {
    let config = app.config();
    let keymap = Keymap::new(&config.shortcuts);
    with_state(app, page, |state, texts| {
        if data {
            state.set_data(data_of(&config));
            let mut fonts = vec![texts.invoke_setting_label("automatic".into())];
            let families = crate::terminal::font::monospace_families();
            fonts.extend(
                families
                    .iter()
                    .map(|family| SharedString::from(family.as_str())),
            );
            let chosen = config.terminal_font.trim();
            let index = if chosen.is_empty() {
                0
            } else {
                match fonts
                    .iter()
                    .skip(1)
                    .position(|font| font.as_str() == chosen)
                {
                    Some(at) => at + 1,
                    None => {
                        // A font that is not installed (any more) stays listed.
                        fonts.push(chosen.into());
                        fonts.len() - 1
                    }
                }
            };
            state.set_fonts(ModelRc::new(VecModel::from(fonts)));
            state.set_font_index(index as i32);
        }
        state.set_modified(flags(|item| modified(&config, item)));
        show_search(&state, &texts, &keymap);
        state.set_version(util::CURRENT_VERSION.into());
        crate::updates_ui::show_settings(app, &state, &texts);
        state.set_accents(ModelRc::new(VecModel::from(
            util::ACCENTS
                .iter()
                .map(|color| util::parse_color(color))
                .collect::<Vec<_>>(),
        )));
        state.set_accent_index(
            util::ACCENTS
                .iter()
                .position(|color| color.eq_ignore_ascii_case(&config.accent))
                .map(|index| index as i32)
                .unwrap_or(-1),
        );
        state.set_colors(ModelRc::new(VecModel::from(
            COLORS
                .iter()
                .map(|color| util::parse_color(color))
                .collect::<Vec<_>>(),
        )));
        if let Page::Workspace(id) = page {
            state.set_in_workspace(true);
            let known = config
                .workspaces
                .iter()
                .find(|known| workspace_id(&known.path) == *id);
            let color = known.map(|known| color_of(&known.path, known.color.as_deref()));
            let index = color
                .and_then(|color| COLORS.iter().position(|candidate| *candidate == color))
                .map(|index| index as i32)
                .unwrap_or(-1);
            state.set_color_index(index);
            let host = app
                .workspaces
                .borrow()
                .get(id)
                .and_then(|workspace| workspace.remote().map(|remote| remote.host.clone()))
                .unwrap_or_default();
            state.set_remote_host(host.into());
        }
    });
}

/// Shows what matches the search: whole sections whose name matches, items
/// by name or hint, shortcuts by name or keys.
fn show_search(state: &SettingsState<'_>, texts: &Texts<'_>, keymap: &Keymap) {
    let query = state.get_search().trim().to_lowercase();
    let has = |text: &str| query.is_empty() || text.to_lowercase().contains(&query);
    let item_shown = |item: &str| {
        let section = ITEMS
            .iter()
            .find(|(_, items)| items.contains(&item))
            .map(|(section, _)| *section)
            .unwrap_or_default();
        has(&texts.invoke_settings_section(section.into()))
            || has(&texts.invoke_setting_label(item.into()))
            || has(&texts.invoke_setting_hint(item.into()))
    };
    let all_keys = item_shown("shortcuts");
    let mut rows = Vec::new();
    for group in [Group::Window, Group::Terminal] {
        let matching: Vec<ShortcutRow> = ACTIONS
            .iter()
            .filter(|info| info.group == group)
            .filter(|info| {
                let keys = keymap.keys(info.action);
                all_keys
                    || has(&texts.invoke_shortcut_label(info.id.into()))
                    || keys.iter().any(|key| has(key))
            })
            .map(|info| {
                let keys = keymap.keys(info.action);
                ShortcutRow {
                    id: info.id.into(),
                    group: SharedString::new(),
                    keys: strings(keys),
                    caps: ModelRc::new(VecModel::from(
                        keys.iter()
                            .map(|key| strings(&keymap::caps(key)))
                            .collect::<Vec<_>>(),
                    )),
                    is_default: keymap::is_default(info.action, keys),
                    warning: keys.iter().any(|key| keymap::used_by_terminals(key)),
                }
            })
            .collect();
        if !matching.is_empty() {
            rows.push(ShortcutRow {
                id: SharedString::new(),
                group: group_id(group).into(),
                keys: ModelRc::default(),
                caps: ModelRc::default(),
                is_default: true,
                warning: false,
            });
            rows.extend(matching);
        }
    }
    state.set_shown(flags(|item| {
        if item == "shortcuts" {
            !rows.is_empty()
        } else {
            item_shown(item)
        }
    }));
    state.set_shortcuts(ModelRc::new(VecModel::from(rows)));
}

/// Shows the configuration on every open settings page; the page `origin`
/// keeps the values in its fields.
pub fn refresh_all(app: &Rc<App>, origin: Option<&Page>) {
    let mut pages = vec![Page::Home];
    pages.extend(app.workspaces.borrow().keys().cloned().map(Page::Workspace));
    for page in pages {
        if is_shown(app, &page) {
            fill(app, &page, origin != Some(&page));
        }
    }
}

/// Saves and applies the configuration after typing pauses.
fn save_later(app: &Rc<App>, origin: &Page) {
    with_state(app, origin, |state, _| {
        let config = app.config();
        state.set_modified(flags(|item| modified(&config, item)));
    });
    let weak = Rc::downgrade(app);
    let origin = origin.clone();
    SAVE_TIMER.with(|timer| {
        timer.start(slint::TimerMode::SingleShot, SAVE_DELAY, move || {
            if let Some(app) = weak.upgrade() {
                save_now(&app, Some(&origin));
            }
        });
    });
}

fn save_now(app: &Rc<App>, origin: Option<&Page>) {
    SAVE_TIMER.with(|timer| timer.stop());
    {
        let mut config = app.config.borrow_mut();
        let normalized = config.clone().normalized();
        *config = normalized;
    }
    app.save_config();
    app.settings_changed_from(origin);
}

/// Saves at once, e.g. before the window closes.
pub fn flush(app: &Rc<App>) {
    if SAVE_TIMER.with(|timer| timer.running()) {
        save_now(app, None);
    }
}

/// Records a key for an action: (action id, slot).
fn set_key(config: &mut Config, id: &str, slot: usize, chord: Option<String>) {
    let Some(info) = keymap::by_id(id) else {
        return;
    };
    let keymap = Keymap::new(&config.shortcuts);
    let mut keys = keymap.keys(info.action).to_vec();
    match chord {
        Some(chord) if slot < keys.len() => keys[slot] = chord,
        Some(chord) => keys.push(chord),
        None if slot < keys.len() => {
            keys.remove(slot);
        }
        None => {}
    }
    keys.dedup();
    keys.truncate(keymap::MAX_KEYS);
    if keymap::is_default(info.action, &keys) {
        config.shortcuts.remove(id);
    } else {
        config.shortcuts.insert(id.to_owned(), keys);
    }
}

/// Takes a chord away from whichever action has it.
fn remove_key(config: &mut Config, chord: &str) {
    let keymap = Keymap::new(&config.shortcuts);
    let Some(action) = keymap.action(chord) else {
        return;
    };
    let info = keymap::info(action);
    let slot = keymap.keys(action).iter().position(|key| key == chord);
    if let Some(slot) = slot {
        set_key(config, info.id, slot, None);
    }
}

/// Runs a shortcut for a key; returns whether it was one.
pub type ShortcutHook = Box<dyn Fn(&str, Modifiers) -> bool>;

/// What the workspace window or start screen does for the page.
pub struct Hooks {
    pub close: Box<dyn Fn()>,
    pub shortcut: ShortcutHook,
    pub set_color: Box<dyn Fn(usize)>,
    pub stop_agent: Box<dyn Fn()>,
}

/// Connects a page's callbacks.
pub fn wire(state: &SettingsState<'_>, app: Weak<App>, page: Page, hooks: Hooks) {
    let hooks = Rc::new(hooks);
    macro_rules! on {
        ($name:ident, |$app:ident, $page:ident $(, $arg:ident)*| $body:expr) => {{
            let weak = app.clone();
            #[allow(unused_variables)]
            let $page = page.clone();
            #[allow(unused_variables)]
            state.$name(move |$($arg),*| {
                if let Some($app) = weak.upgrade() {
                    $body
                }
            });
        }};
    }

    on!(on_edited, |app, page| {
        let data = with_state(&app, &page, |state, _| state.get_data());
        if let Some(data) = data {
            apply_data(&mut app.config.borrow_mut(), &data);
            save_later(&app, &page);
        }
    });
    on!(on_reset, |app, page, item| {
        with_state(&app, &page, |state, _| {
            state.set_capture_error(SharedString::new())
        });
        reset(&mut app.config.borrow_mut(), &item);
        save_now(&app, None);
    });
    on!(on_list_add, |app, page, list, text| {
        {
            let mut config = app.config.borrow_mut();
            if let Some(items) = list_mut(&mut config, &list) {
                for part in list_parts(&list, &text) {
                    if list == "extra-args" || !items.contains(&part) {
                        items.push(part);
                    }
                }
            }
        }
        save_now(&app, None);
    });
    on!(on_list_remove, |app, page, list, index| {
        {
            let mut config = app.config.borrow_mut();
            if let Some(items) = list_mut(&mut config, &list)
                && index >= 0
                && (index as usize) < items.len()
            {
                items.remove(index as usize);
            }
        }
        save_now(&app, None);
    });
    on!(on_searched, |app, page, text| {
        let keymap = app.keymap.borrow().clone();
        with_state(&app, &page, |state, texts| {
            show_search(&state, &texts, &keymap)
        });
    });
    on!(on_capture_key, |app,
                         page,
                         text,
                         control,
                         alt,
                         shift,
                         meta| {
        let modifiers = Modifiers {
            control,
            alt,
            shift,
            meta,
        };
        // A modifier alone: the chord is not complete yet.
        let Some(chord) = keymap::chord(&text, modifiers) else {
            return;
        };
        let Some((id, slot)) = with_state(&app, &page, |state, _| {
            let target = (state.get_capture_id().to_string(), state.get_capture_slot());
            state.set_capture_id(SharedString::new());
            state.set_conflict_chord(chord.clone().into());
            target
        }) else {
            return;
        };
        let owner = app.keymap.borrow().action(&chord).map(keymap::info);
        let error = if !keymap::allowed(&chord) {
            "not-allowed"
        } else {
            match owner {
                Some(owner) if owner.id != id => {
                    with_state(&app, &page, |state, _| {
                        state.set_conflict_with(owner.id.into());
                        state.set_pending_id(id.clone().into());
                        state.set_pending_slot(slot);
                    });
                    "conflict"
                }
                Some(_) => "",
                None => {
                    set_key(
                        &mut app.config.borrow_mut(),
                        &id,
                        slot.max(0) as usize,
                        Some(chord),
                    );
                    save_now(&app, None);
                    ""
                }
            }
        };
        with_state(&app, &page, |state, _| {
            state.set_capture_error(error.into())
        });
    });
    on!(on_capture_cancel, |app, page| {
        with_state(&app, &page, |state, _| {
            state.set_capture_id(SharedString::new())
        });
    });
    on!(on_clear_key, |app, page, id, slot| {
        with_state(&app, &page, |state, _| {
            state.set_capture_id(SharedString::new());
            state.set_capture_error(SharedString::new());
        });
        set_key(
            &mut app.config.borrow_mut(),
            &id,
            slot.max(0) as usize,
            None,
        );
        save_now(&app, None);
    });
    on!(on_conflict_answer, |app, page, replace| {
        let pending = with_state(&app, &page, |state, _| {
            state.set_capture_error(SharedString::new());
            (
                state.get_pending_id().to_string(),
                state.get_pending_slot(),
                state.get_conflict_chord().to_string(),
            )
        });
        if replace && let Some((id, slot, chord)) = pending {
            {
                let mut config = app.config.borrow_mut();
                remove_key(&mut config, &chord);
                set_key(&mut config, &id, slot.max(0) as usize, Some(chord));
            }
            save_now(&app, None);
        }
    });
    on!(on_set_accent, |app, page, index| {
        app.config.borrow_mut().accent = usize::try_from(index)
            .ok()
            .and_then(|index| util::ACCENTS.get(index))
            .map(|color| (*color).to_owned())
            .unwrap_or_default();
        save_now(&app, None);
    });
    on!(on_reset_shortcuts, |app, page| {
        with_state(&app, &page, |state, _| {
            state.set_capture_error(SharedString::new())
        });
        app.config.borrow_mut().shortcuts.clear();
        save_now(&app, None);
    });
    on!(on_check_updates, |app, page| {
        flush(&app);
        let url = app
            .config()
            .update_url(util::GITHUB_UPDATES)
            .unwrap_or_default();
        if !url.is_empty() {
            crate::updates_ui::check_now(&app, url);
        }
    });
    on!(on_install_update, |app, page| crate::updates_ui::install(
        &app
    ));
    on!(on_save_report, |app, page| {
        let shown = match crate::diagnostics::save_report(&app) {
            Ok(path) => path.display().to_string(),
            Err(error) => format!("{error}"),
        };
        with_state(&app, &page, |state, _| state.set_report_path(shown.into()));
    });
    on!(on_open_logs, |app, page| {
        let dir = crate::diagnostics::log_dir(&app.paths);
        let _ = std::fs::create_dir_all(&dir);
        let _ = open::that_detached(dir);
    });
    on!(on_show_report, |app, page| {
        let path = with_state(&app, &page, |state, _| state.get_report_path().to_string());
        if let Some(path) = path.filter(|path| std::path::Path::new(path).is_file()) {
            let _ = open::that_detached(path);
        }
    });
    state.on_open_source(|| {
        let _ = open::that_detached(util::SOURCE_URL);
    });
    state.on_open_licenses(|| {
        let _ = open::that_detached(util::third_party_licenses());
    });
    {
        let hooks = hooks.clone();
        let weak = app.clone();
        state.on_close(move || {
            if let Some(app) = weak.upgrade() {
                flush(&app);
            }
            (hooks.close)();
        });
    }
    {
        let hooks = hooks.clone();
        state.on_set_color(move |index| (hooks.set_color)(index.max(0) as usize));
    }
    {
        let hooks = hooks.clone();
        state.on_stop_agent(move || (hooks.stop_agent)());
    }
    state.on_shortcut(move |text, control, alt, shift, meta| {
        let modifiers = Modifiers {
            control,
            alt,
            shift,
            meta,
        };
        (hooks.shortcut)(&text, modifiers)
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_entries_split() {
        assert_eq!(
            list_parts("extra-args", " --model  opus "),
            ["--model", "opus"]
        );
        assert_eq!(
            list_parts("skip-dirs", "dist, .cache build"),
            ["dist", ".cache", "build"]
        );
    }

    #[test]
    fn keys_replace_and_return_to_defaults() {
        let mut config = Config::default();
        set_key(&mut config, "find", 0, Some("Ctrl+Alt+F".to_owned()));
        assert_eq!(config.shortcuts["find"], ["Ctrl+Alt+F"]);
        assert!(modified(&config, "shortcuts"));
        set_key(&mut config, "find", 0, Some("Ctrl+Shift+F".to_owned()));
        assert!(config.shortcuts.is_empty());
        set_key(&mut config, "shell", 1, None);
        assert_eq!(config.shortcuts["shell"], ["Ctrl+Shift+T"]);
        remove_key(&mut config, "Ctrl+Shift+T");
        assert!(config.shortcuts["shell"].is_empty());
        reset(&mut config, "shortcut:shell");
        assert!(!modified(&config, "shortcuts"));
    }

    #[test]
    fn every_item_resets() {
        let mut config = Config {
            command: "other".to_owned(),
            font_size: 20,
            show_ignored: true,
            ..Config::default()
        };
        for (_, items) in ITEMS {
            for item in *items {
                reset(&mut config, item);
                assert!(!modified(&config, item), "{item}");
            }
        }
    }
}
