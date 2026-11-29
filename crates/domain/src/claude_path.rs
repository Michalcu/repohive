//! Where Claude Code keeps the conversations of a project.

/// Claude Code names the folder of a project after its path with every
/// character other than an ASCII letter or digit replaced by a dash.
pub fn encode_project_path(path: &str) -> String {
    path.chars()
        .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '-' })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_alphanumerics_become_dashes() {
        assert_eq!(
            encode_project_path("/home/me/my_work.ws"),
            "-home-me-my-work-ws"
        );
        assert_eq!(encode_project_path("C:\\Work\\ws"), "C--Work-ws");
        assert_eq!(encode_project_path("/tmp/příliš"), "-tmp-p--li-");
    }
}
