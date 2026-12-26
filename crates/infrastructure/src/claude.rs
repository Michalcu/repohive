//! Claude Code: where its transcripts are, what they say, and the hook server
//! that tells the app what each session is doing.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use domain::claude_path::encode_project_path;
use serde::Deserialize;
use serde_json::{Value, json};

/// Tools whose `tool_use` blocks record which files a session edited.
pub const EDIT_TOOLS: &[&str] = &["Edit", "Write", "MultiEdit", "NotebookEdit"];

pub fn is_edit_tool(name: &str) -> bool {
    EDIT_TOOLS.contains(&name)
}

/// `CLAUDE_CONFIG_DIR`, or `~/.claude`.
pub fn config_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("CLAUDE_CONFIG_DIR").filter(|dir| !dir.is_empty()) {
        return dir.into();
    }
    directories::BaseDirs::new()
        .map(|dirs| dirs.home_dir().join(".claude"))
        .unwrap_or_else(|| PathBuf::from(".claude"))
}

/// The folder with the transcripts of a workspace.
pub fn project_dir(config_dir: &Path, workspace: &Path) -> PathBuf {
    config_dir
        .join("projects")
        .join(encode_project_path(&workspace.to_string_lossy()))
}

pub fn transcript_path(project_dir: &Path, session_id: &str) -> PathBuf {
    project_dir.join(format!("{session_id}.jsonl"))
}

pub fn transcript_exists(project_dir: &Path, session_id: &str) -> bool {
    transcript_path(project_dir, session_id).is_file()
}

/// What the app knows about one conversation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranscriptSummary {
    pub id: String,
    /// The title the user set (`/rename`) or else the one Claude Code made.
    pub title: String,
    pub first_message: String,
    pub modified: SystemTime,
}

#[derive(Debug, Default, Clone)]
struct FileState {
    offset: u64,
    /// Bytes after the last complete line, kept until the line is finished.
    pending: Vec<u8>,
    custom_title: String,
    ai_title: String,
    first_message: String,
    edited: Vec<String>,
    /// The plan file Claude Code named last (`planFilePath`).
    plan_path: String,
    /// The conversation's slug; its plan is `plans/<slug>.md`.
    slug: String,
}

/// Plans larger than this are not shown.
const MAX_PLAN: u64 = 1024 * 1024;

/// The plan of a conversation (plan mode): its file and Markdown text.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Plan {
    pub path: String,
    pub text: String,
}

/// Reads transcripts incrementally: they only grow, so each read continues
/// where the last one ended. Transcripts are never written.
#[derive(Default)]
pub struct TranscriptIndex {
    files: Mutex<HashMap<PathBuf, FileState>>,
}

impl TranscriptIndex {
    pub fn new() -> Self {
        Self::default()
    }

    fn read(&self, path: &Path) -> Option<FileState> {
        let mut files = self.files.lock().expect("transcript index poisoned");
        let state = files.entry(path.to_path_buf()).or_default();
        let length = std::fs::metadata(path).ok()?.len();
        if length < state.offset {
            // Rewritten from scratch; start over.
            *state = FileState::default();
        }
        if length > state.offset {
            let mut file = std::fs::File::open(path).ok()?;
            file.seek(SeekFrom::Start(state.offset)).ok()?;
            let mut reader = BufReader::new(file.take(length - state.offset));
            let mut line = std::mem::take(&mut state.pending);
            loop {
                let read = reader.read_until(b'\n', &mut line).ok()?;
                if read == 0 {
                    break;
                }
                if line.ends_with(b"\n") {
                    apply_line(state, &line);
                    line.clear();
                }
            }
            state.pending = line;
            state.offset = length;
        }
        Some(state.clone())
    }

    /// The title of a conversation, or empty when it has none yet.
    pub fn title(&self, project_dir: &Path, session_id: &str) -> String {
        self.read(&transcript_path(project_dir, session_id))
            .map(|state| best_title(&state))
            .unwrap_or_default()
    }

    /// All conversations of a project, newest first; subagent transcripts
    /// (`agent-*.jsonl`) are left out.
    pub fn list(&self, project_dir: &Path) -> std::io::Result<Vec<TranscriptSummary>> {
        let mut summaries = Vec::new();
        let entries = match std::fs::read_dir(project_dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(summaries),
            Err(error) => return Err(error),
        };
        for entry in entries.filter_map(Result::ok) {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            let Some(id) = name.strip_suffix(".jsonl") else {
                continue;
            };
            if id.starts_with("agent-") || !path.is_file() {
                continue;
            }
            let modified = entry
                .metadata()
                .and_then(|metadata| metadata.modified())
                .unwrap_or(SystemTime::UNIX_EPOCH);
            let Some(state) = self.read(&path) else {
                continue;
            };
            summaries.push(TranscriptSummary {
                id: id.to_owned(),
                title: best_title(&state),
                first_message: state.first_message.clone(),
                modified,
            });
        }
        summaries.sort_by_key(|summary| std::cmp::Reverse(summary.modified));
        Ok(summaries)
    }

    /// Absolute paths (with `/`) of the files a session edited through its
    /// edit tools, including edits made by its subagents.
    pub fn edited_files(&self, project_dir: &Path, session_id: &str) -> Vec<String> {
        let mut files: HashSet<String> = HashSet::new();
        if let Some(state) = self.read(&transcript_path(project_dir, session_id)) {
            files.extend(state.edited);
        }
        let subagents = project_dir.join(session_id).join("subagents");
        if let Ok(entries) = std::fs::read_dir(&subagents) {
            for entry in entries.filter_map(Result::ok) {
                let path = entry.path();
                if path.extension().is_some_and(|ext| ext == "jsonl")
                    && let Some(state) = self.read(&path)
                {
                    files.extend(state.edited);
                }
            }
        }
        let mut files: Vec<String> = files.into_iter().collect();
        files.sort();
        files
    }

    /// The plan of a conversation, if it has one. Plan mode writes the file
    /// Claude Code names, or else `plans/<slug>.md` in its configuration
    /// folder; newer Claude Code also has Claude draft plans outside plan
    /// mode in `plans/<session id>-drafts/`. The newest of them is shown.
    pub fn plan(&self, config_dir: &Path, project_dir: &Path, session_id: &str) -> Option<Plan> {
        let state = self.read(&transcript_path(project_dir, session_id))?;
        let plans = config_dir.join("plans");
        let mut candidates = Vec::new();
        if !state.plan_path.is_empty() {
            candidates.push(PathBuf::from(&state.plan_path));
        } else if !state.slug.is_empty() {
            candidates.push(plans.join(format!("{}.md", state.slug)));
        }
        if plain_id(session_id)
            && let Ok(entries) = std::fs::read_dir(plans.join(format!("{session_id}-drafts")))
        {
            let mut drafts: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
            drafts.sort();
            candidates.extend(drafts);
        }
        let modified = |path: &Path| std::fs::metadata(path).and_then(|m| m.modified()).ok();
        let mut newest: Option<(Plan, Option<SystemTime>)> = None;
        for path in candidates {
            let Some(plan) = read_plan(&path) else {
                continue;
            };
            let time = modified(&path);
            if newest.as_ref().is_none_or(|(_, best)| time > *best) {
                newest = Some((plan, time));
            }
        }
        newest.map(|(plan, _)| plan)
    }
}

/// Whether a session ID is safe to put in a file name.
fn plain_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

/// A plan file: Markdown only, and only up to `MAX_PLAN`.
fn read_plan(path: &Path) -> Option<Plan> {
    if path.extension().is_none_or(|ext| ext != "md") {
        return None;
    }
    let metadata = std::fs::metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() > MAX_PLAN {
        return None;
    }
    let text = std::fs::read_to_string(path).ok()?;
    Some(Plan {
        path: path.to_string_lossy().into_owned(),
        text,
    })
}

/// The string value of `"name":"…"` in a JSON line, without parsing it;
/// only for values without escapes.
fn plain_field(line: &[u8], name: &[u8]) -> Option<String> {
    let start = line.windows(name.len()).position(|window| window == name)? + name.len();
    let rest = &line[start..];
    let end = rest
        .iter()
        .position(|&byte| byte == b'"' || byte == b'\\')?;
    (rest.get(end) == Some(&b'"')).then(|| String::from_utf8_lossy(&rest[..end]).into_owned())
}

fn best_title(state: &FileState) -> String {
    if state.custom_title.is_empty() {
        state.ai_title.clone()
    } else {
        state.custom_title.clone()
    }
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

fn apply_line(state: &mut FileState, line: &[u8]) {
    if state.slug.is_empty()
        && let Some(slug) = plain_field(line, b"\"slug\":\"")
        && !slug.is_empty()
        && slug
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
    {
        state.slug = slug;
    }
    if contains(line, b"\"planFilePath\"")
        && let Ok(record) = serde_json::from_slice::<Value>(line)
        && let Some(path) = find_key(&record, "planFilePath").and_then(Value::as_str)
    {
        state.plan_path = path.to_owned();
    }
    // Transcripts hold large records; parse only the lines that matter.
    let interesting = contains(line, b"\"custom-title\"")
        || contains(line, b"\"ai-title\"")
        || (state.first_message.is_empty() && contains(line, b"\"type\":\"user\""))
        || contains(line, b"\"tool_use\"");
    if !interesting {
        return;
    }
    let Ok(record) = serde_json::from_slice::<Value>(line) else {
        return;
    };
    match record.get("type").and_then(Value::as_str) {
        Some("custom-title") => {
            if let Some(title) = record.get("customTitle").and_then(Value::as_str) {
                state.custom_title = title.trim().to_owned();
            }
        }
        Some("ai-title") => {
            if let Some(title) = record.get("aiTitle").and_then(Value::as_str) {
                state.ai_title = title.trim().to_owned();
            }
        }
        Some("user") if state.first_message.is_empty() => {
            if let Some(text) = first_message(&record) {
                state.first_message = text;
            }
        }
        Some("assistant") => collect_edits(&record, &mut state.edited),
        _ => {}
    }
}

/// The first value of `key` anywhere in a record.
fn find_key<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    match value {
        Value::Object(map) => map
            .get(key)
            .or_else(|| map.values().find_map(|value| find_key(value, key))),
        Value::Array(items) => items.iter().find_map(|value| find_key(value, key)),
        _ => None,
    }
}

/// The text of a user record that the user typed, if it is one.
fn first_message(record: &Value) -> Option<String> {
    let flag = |name: &str| record.get(name).and_then(Value::as_bool).unwrap_or(false);
    if flag("isMeta") || flag("isSidechain") {
        return None;
    }
    let content = record.get("message")?.get("content")?;
    let text = match content {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter(|part| part.get("type").and_then(Value::as_str) == Some("text"))
            .filter_map(|part| part.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => return None,
    };
    let text = text.trim();
    if text.is_empty() || text.starts_with('<') {
        return None;
    }
    Some(text.split_whitespace().collect::<Vec<_>>().join(" "))
}

fn collect_edits(record: &Value, edited: &mut Vec<String>) {
    let Some(parts) = record
        .get("message")
        .and_then(|message| message.get("content"))
        .and_then(Value::as_array)
    else {
        return;
    };
    let cwd = record
        .get("cwd")
        .and_then(Value::as_str)
        .unwrap_or_default();
    for part in parts {
        if part.get("type").and_then(Value::as_str) != Some("tool_use") {
            continue;
        }
        let name = part.get("name").and_then(Value::as_str).unwrap_or_default();
        if !is_edit_tool(name) {
            continue;
        }
        let input = part.get("input");
        let path = input
            .and_then(|input| {
                input
                    .get("file_path")
                    .or_else(|| input.get("notebook_path"))
            })
            .and_then(Value::as_str);
        if let Some(path) = path {
            let absolute = absolute_path(cwd, path);
            if !edited.contains(&absolute) {
                edited.push(absolute);
            }
        }
    }
}

/// Resolves a path against a working directory and normalizes it to `/`
/// separators without `.` and `..`.
pub fn absolute_path(cwd: &str, path: &str) -> String {
    let path = path.replace('\\', "/");
    let joined = if Path::new(&path).is_absolute() || path.starts_with('/') || has_drive(&path) {
        PathBuf::from(&path)
    } else {
        Path::new(&cwd.replace('\\', "/")).join(&path)
    };
    let mut parts: Vec<String> = Vec::new();
    let mut prefix = String::new();
    for component in joined.components() {
        match component {
            Component::Prefix(value) => {
                prefix = value.as_os_str().to_string_lossy().replace('\\', "/")
            }
            Component::RootDir => {}
            Component::CurDir => {}
            Component::ParentDir => {
                parts.pop();
            }
            Component::Normal(part) => parts.push(part.to_string_lossy().into_owned()),
        }
    }
    format!("{prefix}/{}", parts.join("/"))
}

fn has_drive(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic()
}

/// A hook call from a session.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HookEvent {
    /// The tree item the session belongs to.
    pub key: String,
    pub event_name: String,
    pub session_id: String,
    /// Set for events of subagents.
    pub agent_id: String,
    pub tool_name: String,
    pub notification_type: String,
    /// What the user submitted (`UserPromptSubmit`).
    pub prompt: String,
}

/// What the status line of a session reports.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct StatusReport {
    #[serde(skip)]
    pub key: String,
    pub model: StatusModel,
    pub effort: StatusEffort,
    pub context_window: StatusContext,
    pub cost: StatusCost,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct StatusModel {
    pub display_name: String,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct StatusEffort {
    pub level: String,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct StatusContext {
    pub context_window_size: u64,
    pub used_percentage: Option<f64>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct StatusCost {
    pub total_cost_usd: f64,
}

pub type HookHandler = Arc<dyn Fn(HookEvent) + Send + Sync>;
pub type StatusHandler = Arc<dyn Fn(StatusReport) + Send + Sync>;

/// An HTTP server on 127.0.0.1 with a random port. A random token in the
/// path keeps other local programs from posting events.
pub struct HookServer {
    server: Arc<tiny_http::Server>,
    base: String,
}

impl HookServer {
    pub fn start(on_hook: HookHandler, on_status: StatusHandler) -> anyhow::Result<Self> {
        let server =
            tiny_http::Server::http("127.0.0.1:0").map_err(|error| anyhow::anyhow!("{error}"))?;
        let port = server
            .server_addr()
            .to_ip()
            .map(|address| address.port())
            .ok_or_else(|| anyhow::anyhow!("hook server has no TCP address"))?;
        let token = uuid::Uuid::new_v4().simple().to_string();
        let server = Arc::new(server);
        let worker = server.clone();
        let prefix_hook = format!("/{token}/hook/");
        let prefix_status = format!("/{token}/status/");
        std::thread::Builder::new()
            .name("hook-server".into())
            .spawn(move || {
                for mut request in worker.incoming_requests() {
                    let url = request.url().to_owned();
                    let mut body = Vec::new();
                    let _ = request
                        .as_reader()
                        .take(4 * 1024 * 1024)
                        .read_to_end(&mut body);
                    let known = if let Some(key) = url.strip_prefix(&prefix_hook) {
                        if let Some(event) = parse_hook(key, &body) {
                            on_hook(event);
                        }
                        true
                    } else if let Some(key) = url.strip_prefix(&prefix_status) {
                        if let Some(report) = parse_status(key, &body) {
                            on_status(report);
                        }
                        true
                    } else {
                        false
                    };
                    let response = if known {
                        tiny_http::Response::from_string("{}").with_header(
                            "Content-Type: application/json"
                                .parse::<tiny_http::Header>()
                                .expect("static header"),
                        )
                    } else {
                        tiny_http::Response::from_string("").with_status_code(404)
                    };
                    let _ = request.respond(response);
                }
            })?;
        Ok(Self {
            server,
            base: format!("http://127.0.0.1:{port}/{token}"),
        })
    }

    pub fn hook_url(&self, key: &str) -> String {
        format!("{}/hook/{key}", self.base)
    }

    pub fn status_url(&self, key: &str) -> String {
        format!("{}/status/{key}", self.base)
    }

    pub fn close(&self) {
        self.server.unblock();
    }
}

/// A hook call from its JSON body.
pub fn parse_hook(key: &str, body: &[u8]) -> Option<HookEvent> {
    let value: Value = serde_json::from_slice(body).ok()?;
    let text = |name: &str| {
        value
            .get(name)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    Some(HookEvent {
        key: key.to_owned(),
        event_name: text("hook_event_name"),
        session_id: text("session_id"),
        agent_id: text("agent_id"),
        tool_name: text("tool_name"),
        notification_type: text("notification_type"),
        prompt: text("prompt"),
    })
}

/// The Claude Code settings passed to a session with `--settings`: HTTP hooks
/// that report its state, and a status line that reports model and context.
/// Claude Code merges them with the user's own settings.
pub fn session_settings(hook_url: &str, status_line_command: Option<&str>) -> Value {
    let hook = json!([{ "hooks": [{ "type": "http", "url": hook_url, "timeout": 5 }] }]);
    let tool_hook =
        json!([{ "matcher": "*", "hooks": [{ "type": "http", "url": hook_url, "timeout": 5 }] }]);
    let mut settings = json!({
        "hooks": {
            "UserPromptSubmit": hook,
            "PreToolUse": tool_hook,
            "PostToolUse": tool_hook,
            "Stop": hook,
            "Notification": hook,
        }
    });
    if let Some(command) = status_line_command {
        settings["statusLine"] = json!({ "type": "command", "command": command, "padding": 0 });
    }
    settings
}

/// A status line report from its JSON body.
pub fn parse_status(key: &str, body: &[u8]) -> Option<StatusReport> {
    let mut report: StatusReport = serde_json::from_slice(body).ok()?;
    report.key = key.to_owned();
    Some(report)
}

/// A command line for a hook or the status line that runs `program` with
/// `args`, which must be words of letters, digits and `-_.:/`.
///
/// On Unix it is for `sh`. On Windows Claude Code runs these commands with
/// Git Bash, or with PowerShell when Git is not installed, so the line must
/// mean the same to both: a bare path with forward slashes when the path
/// has nothing either shell would take apart, otherwise PowerShell with the
/// command encoded (slower to start, but the same everywhere).
pub fn command_line(program: &Path, args: &[&str]) -> String {
    debug_assert!(args.iter().all(|arg| arg.chars().all(plain_char)));
    let program = program.to_string_lossy();
    if cfg!(windows) {
        // "C:\Program Files\…" as "C:\PROGRA~1\…" where the volume keeps
        // short names: a bare path again, which starts much faster than
        // PowerShell.
        #[cfg(windows)]
        let program = match short_path(&program) {
            Some(short) if !program.chars().all(plain_char) && short.chars().all(plain_char) => {
                short.into()
            }
            _ => program,
        };
        windows_command_line(&program, args)
    } else {
        let mut line = format!("'{}'", program.replace('\'', "'\\''"));
        for arg in args {
            line.push(' ');
            line.push_str(arg);
        }
        line
    }
}

fn plain_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '-' | '_' | '.' | ':' | '/' | '\\' | '~')
}

/// The 8.3 form of an existing path, when the volume has one.
#[cfg(windows)]
fn short_path(path: &str) -> Option<String> {
    use windows_sys::Win32::Storage::FileSystem::GetShortPathNameW;
    let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
    let mut buffer = vec![0u16; 1024];
    // SAFETY: both buffers are valid; the length is the output buffer's.
    let length =
        unsafe { GetShortPathNameW(wide.as_ptr(), buffer.as_mut_ptr(), buffer.len() as u32) };
    if length == 0 || length as usize >= buffer.len() {
        return None;
    }
    String::from_utf16(&buffer[..length as usize]).ok()
}

fn windows_command_line(program: &str, args: &[&str]) -> String {
    use base64::Engine;
    let slashed = program.replace('\\', "/");
    if !slashed.is_empty() && slashed.chars().all(plain_char) && !slashed.starts_with('-') {
        let mut line = slashed;
        for arg in args {
            line.push(' ');
            line.push_str(arg);
        }
        return line;
    }
    let mut script = format!("& '{}'", program.replace('\'', "''"));
    for arg in args {
        script.push(' ');
        script.push_str(arg);
    }
    script.push_str("; exit $LASTEXITCODE");
    let utf16: Vec<u8> = script
        .encode_utf16()
        .flat_map(|unit| unit.to_le_bytes())
        .collect();
    format!(
        "powershell.exe -NoProfile -NonInteractive -InputFormat None -EncodedCommand {}",
        base64::engine::general_purpose::STANDARD.encode(utf16)
    )
}

/// The settings for a session run by the agent: hooks and the status line
/// are commands that hand the JSON to the agent over its socket, so nothing
/// listens on a network port.
pub fn command_session_settings(hook_command: &str, status_line_command: &str) -> Value {
    let hook = json!([{ "hooks": [{ "type": "command", "command": hook_command, "timeout": 5 }] }]);
    let tool_hook = json!([{
        "matcher": "*",
        "hooks": [{ "type": "command", "command": hook_command, "timeout": 5 }]
    }]);
    json!({
        "hooks": {
            "UserPromptSubmit": hook,
            "PreToolUse": tool_hook,
            "PostToolUse": tool_hook,
            "Stop": hook,
            "Notification": hook,
        },
        "statusLine": { "type": "command", "command": status_line_command, "padding": 0 },
    })
}

impl StatusReport {
    pub fn info(&self) -> domain::session::SessionInfo {
        domain::session::SessionInfo {
            model: self.model.display_name.clone(),
            effort: self.effort.level.clone(),
            context_known: self.context_window.used_percentage.is_some(),
            context_percent: self.context_window.used_percentage.unwrap_or(0.0),
            context_size: self.context_window.context_window_size,
            cost_usd: self.cost.total_cost_usd,
        }
    }
}

/// The status line mode of the app binary: passes the JSON Claude Code
/// writes to standard input on to the hook server and prints nothing.
pub fn forward_status_line(url: &str, input: impl Read) {
    let mut body = Vec::new();
    if input.take(1024 * 1024).read_to_end(&mut body).is_err() {
        return;
    }
    let agent = ureq::Agent::config_builder()
        .timeout_global(Some(std::time::Duration::from_secs(2)))
        .build()
        .new_agent();
    let _ = agent
        .post(url)
        .header("Content-Type", "application/json")
        .send(&body[..]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(windows)]
    fn spaced_programs_use_their_short_name_where_there_is_one() {
        let dir = std::env::temp_dir().join(format!("rh short {}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let program = dir.join("agent.exe");
        std::fs::write(&program, b"").unwrap();
        let line = command_line(&program, &["hook", "w"]);
        // The volume decides whether there are short names; either way the
        // line has no space in the path.
        let short = short_path(&program.to_string_lossy());
        match short {
            Some(short) if !short.contains(' ') => {
                assert_eq!(line, format!("{} hook w", short.replace('\\', "/")));
            }
            _ => assert!(line.starts_with("powershell.exe "), "{line}"),
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn command_lines_mean_the_same_in_every_shell() {
        assert_eq!(
            windows_command_line(
                r"C:\Users\dev\AppData\Local\a\agent.exe",
                &["hook", "w1", "k-2"]
            ),
            "C:/Users/dev/AppData/Local/a/agent.exe hook w1 k-2"
        );
        assert_eq!(
            windows_command_line(r"C:\Users\Jiří\agent.exe", &["x"]),
            "C:/Users/Jiří/agent.exe x"
        );
        let spaced = windows_command_line(
            r"C:\Program Files\Jan's\a.exe",
            &["--statusline", "http://127.0.0.1:5/s/k"],
        );
        let encoded = spaced
            .strip_prefix(
                "powershell.exe -NoProfile -NonInteractive -InputFormat None -EncodedCommand ",
            )
            .unwrap();
        use base64::Engine;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .unwrap();
        let units: Vec<u16> = bytes
            .chunks(2)
            .map(|p| u16::from_le_bytes([p[0], p[1]]))
            .collect();
        assert_eq!(
            String::from_utf16(&units).unwrap(),
            "& 'C:\\Program Files\\Jan''s\\a.exe' --statusline http://127.0.0.1:5/s/k; exit $LASTEXITCODE"
        );
        #[cfg(unix)]
        assert_eq!(
            command_line(Path::new("/opt/o'neil/agent"), &["hook", "w"]),
            "'/opt/o'\\''neil/agent' hook w"
        );
    }
    use std::io::Write;

    fn write_lines(path: &Path, lines: &[Value]) {
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .unwrap();
        for line in lines {
            writeln!(file, "{line}").unwrap();
        }
    }

    fn tempdir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("repohive-claude-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn edit(cwd: &str, name: &str, path: &str) -> Value {
        json!({"type": "assistant", "cwd": cwd, "message": {"content": [
            {"type": "text", "text": "ok"},
            {"type": "tool_use", "name": name, "input": {"file_path": path}}
        ]}})
    }

    #[test]
    fn reads_titles_first_message_and_edits_incrementally() {
        let dir = tempdir();
        let id = "11111111-2222-3333-4444-555555555555";
        let path = transcript_path(&dir, id);
        write_lines(
            &path,
            &[
                json!({"type": "user", "isMeta": true, "message": {"content": "<meta>"}}),
                json!({"type": "user", "message": {"content": "<command-name>/clear</command-name>"}}),
                json!({"type": "user", "message": {"content": [{"type": "text", "text": "Fix the\nlogin page"}]}}),
                edit("/ws", "Edit", "svc/src/a.rs"),
                edit("/ws", "Read", "/ws/ignored.rs"),
                json!({"type": "ai-title", "aiTitle": "Login fix"}),
            ],
        );
        let index = TranscriptIndex::new();
        assert_eq!(index.title(&dir, id), "Login fix");
        let list = index.list(&dir).unwrap();
        assert_eq!(list[0].first_message, "Fix the login page");
        assert_eq!(index.edited_files(&dir, id), ["/ws/svc/src/a.rs"]);

        write_lines(
            &path,
            &[
                json!({"type": "custom-title", "customTitle": "Mine"}),
                edit("/ws", "Write", "/ws/other/../b.txt"),
            ],
        );
        let subagents = dir.join(id).join("subagents");
        std::fs::create_dir_all(&subagents).unwrap();
        write_lines(
            &subagents.join("agent-x.jsonl"),
            &[edit("/ws", "MultiEdit", "/ws/c.md")],
        );
        assert_eq!(index.title(&dir, id), "Mine");
        assert_eq!(
            index.edited_files(&dir, id),
            ["/ws/b.txt", "/ws/c.md", "/ws/svc/src/a.rs"]
        );
    }

    #[test]
    fn finds_the_plan_of_a_conversation() {
        let config = tempdir();
        let project = config.join("projects").join("ws");
        std::fs::create_dir_all(&project).unwrap();
        let id = "11111111-2222-3333-4444-555555555555";
        let path = transcript_path(&project, id);
        let index = TranscriptIndex::new();

        // No plan yet: a slug, but no file with it.
        write_lines(
            &path,
            &[json!({"type": "user", "slug": "brave-plan", "message": {"content": "Plan it"}})],
        );
        assert_eq!(index.plan(&config, &project, id), None);

        // Plan mode wrote plans/<slug>.md.
        std::fs::create_dir_all(config.join("plans")).unwrap();
        std::fs::write(config.join("plans/brave-plan.md"), "# Plan\n- one\n").unwrap();
        let plan = index.plan(&config, &project, id).unwrap();
        assert_eq!(plan.text, "# Plan\n- one\n");
        assert!(plan.path.ends_with("brave-plan.md"));

        // The file Claude Code names wins, wherever it is.
        let elsewhere = config.join("elsewhere.md");
        std::fs::write(&elsewhere, "# Other").unwrap();
        write_lines(
            &path,
            &[
                json!({"type": "attachment", "slug": "brave-plan", "attachment": {
                    "type": "plan_mode", "planFilePath": elsewhere.to_string_lossy()
                }}),
            ],
        );
        assert_eq!(index.plan(&config, &project, id).unwrap().text, "# Other");

        // Only Markdown files are read.
        write_lines(
            &path,
            &[json!({"type": "attachment", "attachment": {"planFilePath": "/etc/passwd"}})],
        );
        assert_eq!(index.plan(&config, &project, id), None);

        // A plan Claude drafted outside plan mode, for the sidebar.
        let drafts = config.join(format!("plans/{id}-drafts"));
        std::fs::create_dir_all(&drafts).unwrap();
        std::fs::write(drafts.join("notes.txt"), "not a plan").unwrap();
        std::fs::write(drafts.join("plan-for-review.md"), "# Drafted").unwrap();
        let plan = index.plan(&config, &project, id).unwrap();
        assert_eq!(plan.text, "# Drafted");
        assert!(plan.path.ends_with("plan-for-review.md"));

        // A newer plan mode plan wins over an older draft.
        let older = SystemTime::now() - std::time::Duration::from_secs(60);
        std::fs::File::options()
            .write(true)
            .open(drafts.join("plan-for-review.md"))
            .unwrap()
            .set_modified(older)
            .unwrap();
        write_lines(
            &path,
            &[json!({"type": "attachment", "attachment": {
                "planFilePath": elsewhere.to_string_lossy()
            }})],
        );
        assert_eq!(index.plan(&config, &project, id).unwrap().text, "# Other");

        // Drafts of another conversation are not this one's plan.
        assert_eq!(index.plan(&config, &project, "../x"), None);
        std::fs::remove_dir_all(&config).unwrap();
    }

    #[test]
    fn subagent_transcripts_are_not_listed() {
        let dir = tempdir();
        write_lines(
            &dir.join("agent-1.jsonl"),
            &[json!({"type": "user", "message": {"content": "x"}})],
        );
        write_lines(
            &dir.join("abc.jsonl"),
            &[json!({"type": "user", "message": {"content": "hi"}})],
        );
        let list = TranscriptIndex::new().list(&dir).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].id, "abc");
        assert!(
            TranscriptIndex::new()
                .list(&dir.join("missing"))
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn absolute_paths_are_normalized() {
        assert_eq!(absolute_path("/ws", "a/./b/../c.rs"), "/ws/a/c.rs");
        assert_eq!(absolute_path("/ws", "/abs/x"), "/abs/x");
    }

    #[test]
    fn hook_server_receives_events() {
        let (hooks, statuses) = (
            Arc::new(Mutex::new(Vec::new())),
            Arc::new(Mutex::new(Vec::new())),
        );
        let (h, s) = (hooks.clone(), statuses.clone());
        let server = HookServer::start(
            Arc::new(move |event| h.lock().unwrap().push(event)),
            Arc::new(move |report| s.lock().unwrap().push(report)),
        )
        .unwrap();
        let body = json!({"hook_event_name": "Notification", "session_id": "s1", "notification_type": "permission_prompt"});
        ureq::post(&server.hook_url("k1"))
            .send(body.to_string())
            .unwrap();
        let status = json!({"model": {"display_name": "Opus"}, "context_window": {"context_window_size": 200000, "used_percentage": 12.5}});
        forward_status_line(&server.status_url("k1"), status.to_string().as_bytes());
        let wrong = server.hook_url("k1").replace("/hook/", "/nope/");
        assert!(ureq::post(&wrong).send(body.to_string()).is_err());
        let hooks = hooks.lock().unwrap();
        assert_eq!(hooks[0].key, "k1");
        assert_eq!(hooks[0].notification_type, "permission_prompt");
        let statuses = statuses.lock().unwrap();
        assert_eq!(statuses[0].model.display_name, "Opus");
        assert_eq!(statuses[0].context_window.used_percentage, Some(12.5));
        server.close();
    }

    #[test]
    fn settings_hold_http_hooks_and_status_line() {
        let settings = session_settings(
            "http://127.0.0.1:1/t/hook/k",
            Some("repohive --statusline x"),
        );
        assert_eq!(settings["hooks"]["Stop"][0]["hooks"][0]["type"], "http");
        assert_eq!(settings["hooks"]["PostToolUse"][0]["matcher"], "*");
        assert_eq!(settings["statusLine"]["command"], "repohive --statusline x");
    }
}
