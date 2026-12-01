//! The askpass mode: ssh runs the app as `SSH_ASKPASS` with one question.
//! The answer goes to standard output; cancelling ends with status 1, which
//! makes ssh give up. Nothing is stored or logged.

use std::cell::RefCell;
use std::io::Write;
use std::rc::Rc;

use slint::ComponentHandle;

use crate::AskpassWindow;

/// The environment variable RepoHive sets for ssh; it names the host.
pub const HOST_VARIABLE: &str = "REPOHIVE_ASKPASS_HOST";

/// What kind of answer a question wants.
fn kind(prompt: &str, prompt_variable: Option<&str>) -> &'static str {
    match prompt_variable {
        Some("confirm") => "confirm",
        Some("none") => "notice",
        _ if prompt.contains("(yes/no") => "confirm",
        _ => "secret",
    }
}

/// Shows the question; returns the process exit status.
pub fn run(host: &str, prompt: &str) -> i32 {
    let prompt_variable = std::env::var("SSH_ASKPASS_PROMPT").ok();
    let kind = kind(prompt, prompt_variable.as_deref());
    let window = match AskpassWindow::new() {
        Ok(window) => window,
        Err(_) => return 1,
    };
    let language = crate::util::system_language();
    let _ = slint::select_bundled_translation(if language == "cs" { "cs" } else { "" });
    window.set_host(host.into());
    window.set_prompt(prompt.trim().into());
    window.set_kind(kind.into());
    let answer: Rc<RefCell<Option<String>>> = Rc::default();
    {
        let answer = answer.clone();
        window.on_answer(move |text| {
            *answer.borrow_mut() = Some(text.to_string());
            let _ = slint::quit_event_loop();
        });
    }
    window.on_cancel(|| {
        let _ = slint::quit_event_loop();
    });
    if window.show().is_err() || slint::run_event_loop().is_err() {
        return 1;
    }
    let _ = window.hide();
    let Some(text) = answer.borrow_mut().take() else {
        return 1;
    };
    // A confirmation asked through SSH_ASKPASS_PROMPT is answered by the
    // exit status alone.
    if prompt_variable.as_deref() != Some("confirm") {
        let mut stdout = std::io::stdout().lock();
        let _ = writeln!(stdout, "{text}");
        let _ = stdout.flush();
    }
    0
}

#[cfg(test)]
mod tests {
    use super::kind;

    #[test]
    fn question_kinds() {
        let host_key = "The authenticity of host 'box' can't be established.\nAre you sure you want to continue connecting (yes/no/[fingerprint])?";
        assert_eq!(kind(host_key, None), "confirm");
        assert_eq!(kind("dev@box's password:", None), "secret");
        assert_eq!(kind("Enter passphrase for key:", None), "secret");
        assert_eq!(kind("Allow use of key?", Some("confirm")), "confirm");
        assert_eq!(kind("Touch your key", Some("none")), "notice");
    }
}
