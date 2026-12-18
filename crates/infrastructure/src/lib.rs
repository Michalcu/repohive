//! Everything RepoHive does with the outside world: files, processes, the
//! terminal, git and Claude Code.

pub mod claude;
pub mod git;
pub mod overview;
pub mod pastes;
pub mod paths;
pub mod pty;
pub mod remote;
pub mod snapshot;
pub mod store;
pub mod terminal;
#[cfg(feature = "updates")]
pub mod updates;
