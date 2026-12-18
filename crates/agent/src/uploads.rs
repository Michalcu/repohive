//! Files pasted into terminals of remote sessions: the client sends them in
//! pieces and the agent keeps them in the workspace (see
//! `infrastructure::pastes`). Only a client that opened the workspace may
//! upload into it, and only as much as it announced.

use std::collections::HashMap;
use std::fs::File;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use base64::Engine;
use infrastructure::pastes;
use protocol::Response;

use crate::daemon::Daemon;

/// Uploads one client may have under way at once.
const MAX_OPEN: usize = 4;
/// An upload that has not finished in this long is dropped.
const ABANDONED: Duration = Duration::from_secs(3600);

pub struct Upload {
    client: u64,
    /// The session the file is pasted into.
    key: String,
    workspace: PathBuf,
    name: String,
    size: u64,
    written: u64,
    file: File,
    partial: PathBuf,
    started: Instant,
}

impl Upload {
    fn discard(self) {
        drop(self.file);
        let _ = std::fs::remove_file(&self.partial);
    }
}

pub type Uploads = HashMap<u64, Upload>;

impl Daemon {
    pub fn upload_begin(
        &self,
        client: u64,
        workspace: &str,
        key: &str,
        name: &str,
        size: u64,
    ) -> anyhow::Result<Response> {
        crate::workspaces::check_key(key)?;
        if size > pastes::MAX_FILE {
            bail!(
                "the file is larger than {} MB",
                pastes::MAX_FILE / 1024 / 1024
            );
        }
        let dir = {
            let workspaces = self.workspaces.lock().expect("workspaces poisoned");
            let entry = workspaces.get(workspace).context("unknown workspace")?;
            if !entry.has_client(client) {
                bail!("the workspace is not open on this connection");
            }
            entry.path().to_owned()
        };
        let mut uploads = self.uploads.lock().expect("uploads poisoned");
        let abandoned: Vec<u64> = uploads
            .iter()
            .filter(|(_, upload)| upload.started.elapsed() > ABANDONED)
            .map(|(id, _)| *id)
            .collect();
        for id in abandoned {
            if let Some(upload) = uploads.remove(&id) {
                upload.discard();
            }
        }
        if uploads
            .values()
            .filter(|upload| upload.client == client)
            .count()
            >= MAX_OPEN
        {
            bail!("too many uploads at once");
        }
        let (partial, file) = pastes::new_partial(&dir)?;
        let id = self.next_upload.fetch_add(1, Ordering::Relaxed);
        uploads.insert(
            id,
            Upload {
                client,
                key: key.to_owned(),
                workspace: dir,
                name: pastes::sanitize_name(name),
                size,
                written: 0,
                file,
                partial,
                started: Instant::now(),
            },
        );
        Ok(Response::Upload { id })
    }

    pub fn upload_chunk(&self, client: u64, id: u64, data: &str) -> anyhow::Result<Response> {
        let mut uploads = self.uploads.lock().expect("uploads poisoned");
        let upload = match uploads.get_mut(&id) {
            Some(upload) if upload.client == client => upload,
            _ => bail!("no such upload"),
        };
        let result = base64::engine::general_purpose::STANDARD
            .decode(data)
            .context("the data is not base64")
            .and_then(|bytes| {
                if upload.written + bytes.len() as u64 > upload.size {
                    bail!("more data than announced");
                }
                upload
                    .file
                    .write_all(&bytes)
                    .context("could not write the file")?;
                upload.written += bytes.len() as u64;
                Ok(())
            });
        if result.is_err()
            && let Some(upload) = uploads.remove(&id)
        {
            upload.discard();
        }
        result.map(|()| Response::Done)
    }

    pub fn upload_end(&self, client: u64, id: u64) -> anyhow::Result<Response> {
        let upload = {
            let mut uploads = self.uploads.lock().expect("uploads poisoned");
            match uploads.get(&id) {
                Some(upload) if upload.client == client => {}
                _ => bail!("no such upload"),
            }
            uploads.remove(&id).expect("checked above")
        };
        if upload.written != upload.size {
            upload.discard();
            bail!("the file ended early");
        }
        let Upload {
            file,
            workspace,
            partial,
            name,
            key,
            ..
        } = upload;
        let result = file
            .sync_all()
            .context("could not write the file")
            .and_then(|()| {
                drop(file);
                pastes::finish(&workspace, &partial, &name, &key)
            });
        match result {
            Ok(path) => Ok(Response::Path { path }),
            Err(error) => {
                let _ = std::fs::remove_file(&partial);
                Err(error)
            }
        }
    }

    /// Uploads of a client that went away are dropped.
    pub fn uploads_gone(&self, client: u64) {
        let mut uploads = self.uploads.lock().expect("uploads poisoned");
        let ids: Vec<u64> = uploads
            .iter()
            .filter(|(_, upload)| upload.client == client)
            .map(|(id, _)| *id)
            .collect();
        for id in ids {
            if let Some(upload) = uploads.remove(&id) {
                upload.discard();
            }
        }
    }
}
