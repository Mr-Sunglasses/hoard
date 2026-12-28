//! Checking a saved model: is every file there, and unchanged?
//!
//! Files are compared with the checksums Hoard noted when it saved them, so this works offline.
//! Models saved by older versions have none; for those Hugging Face is asked once, and the answer
//! is kept. Hashing many gigabytes takes a while, so it runs in the background, one model at a
//! time to go easy on the disks, and the UI polls.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
};

use serde::Serialize;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

use crate::{
    checksum::Checksum,
    claims::Claim,
    download::find_problem,
    error::{Error, Result, blocking},
    hub::{Hub, RepoFile},
    selection,
    storage::{self, FileRecord, Meta},
};

#[derive(Clone, Copy, PartialEq, Serialize, Debug)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Waiting,
    Running,
    Done,
    Error,
}

#[derive(Clone, Serialize)]
pub struct Problem {
    pub path: String,
    /// "missing", "wrong size" or "changed or corrupted"
    pub issue: &'static str,
}

#[derive(Clone, Serialize)]
pub struct CheckView {
    pub status: Status,
    checked_bytes: u64,
    total_bytes: u64,
    file_count: usize,
    pub problems: Vec<Problem>,
    error: Option<String>,
}

struct Check {
    view: Mutex<CheckView>,
    checked_bytes: AtomicU64,
}

pub struct Checks {
    hub: Arc<Hub>,
    /// The last check of each model, until its files change.
    checks: Mutex<HashMap<String, Arc<Check>>>,
    turn: Semaphore,
    closing: CancellationToken,
}

impl Checks {
    pub fn new(hub: Arc<Hub>, closing: CancellationToken) -> Self {
        Self { hub, checks: Mutex::default(), turn: Semaphore::new(1), closing }
    }

    pub fn status(&self, name: &str) -> Option<CheckView> {
        let check = self.checks.lock().unwrap().get(name)?.clone();
        let mut view = check.view.lock().unwrap().clone();
        view.checked_bytes = check.checked_bytes.load(Relaxed);
        Some(view)
    }

    /// The model's files are about to change, so an earlier check no longer holds.
    pub fn forget(&self, name: &str) {
        self.checks.lock().unwrap().remove(name);
    }

    pub fn start(self: &Arc<Self>, name: &str, dir: PathBuf, meta: Meta, claim: Claim) -> CheckView {
        let view = CheckView {
            status: Status::Waiting,
            checked_bytes: 0,
            total_bytes: 0,
            file_count: 0,
            problems: Vec::new(),
            error: None,
        };
        let check = Arc::new(Check { view: Mutex::new(view.clone()), checked_bytes: AtomicU64::new(0) });
        self.checks.lock().unwrap().insert(name.to_owned(), check.clone());

        let checks = self.clone();
        tokio::spawn(async move {
            let result = checks.run(&check, dir, meta).await;
            drop(claim); // first, so whoever sees the result can act on it
            let mut view = check.view.lock().unwrap();
            match result {
                Ok(()) => view.status = Status::Done,
                Err(err) => {
                    view.status = Status::Error;
                    view.error = Some(err.message);
                }
            }
        });
        view
    }

    async fn run(&self, check: &Arc<Check>, dir: PathBuf, mut meta: Meta) -> Result<()> {
        let _turn = self.turn.acquire().await.map_err(|e| Error::internal(e.to_string()))?;
        check.view.lock().unwrap().status = Status::Running;

        let known = known_files(&meta);
        let first_time = known.is_none();
        let files = match known {
            Some(files) => files,
            None => self.ask_hub(&meta).await?,
        };
        {
            let mut view = check.view.lock().unwrap();
            view.file_count = files.len();
            view.total_bytes = files.iter().map(|f| f.size).sum();
        }

        let (check, closing) = (check.clone(), self.closing.clone());
        blocking(move || {
            for file in &files {
                compare(&dir, file, &check, &closing)?;
            }
            if first_time {
                meta.files = files.iter().map(|f| (f.path.clone(), FileRecord::from(f))).collect();
                // Only saves asking again, so not being able to write isn't a problem.
                if let Err(err) = storage::write_meta(&dir, &meta) {
                    tracing::warn!("can't write to {}: {err}", dir.display());
                }
            }
            Ok(())
        })
        .await
    }

    async fn ask_hub(&self, meta: &Meta) -> Result<Vec<RepoFile>> {
        let sha = meta.sha.as_deref().ok_or_else(|| Error::bad_request("The commit of this model isn't known"))?;
        let info = self.hub.model_info(&meta.repo_id, sha).await?;
        Ok(info.files.into_iter().filter(|f| selection::selected(&f.path, meta.include.as_deref())).collect())
    }
}

/// What should be on disk according to `.hoard.json`, if it says so for every file.
fn known_files(meta: &Meta) -> Option<Vec<RepoFile>> {
    let file = |(path, record): (&String, &FileRecord)| {
        let checksum = Checksum::try_from(record.checksum.clone()?).ok()?;
        Some(RepoFile { path: path.clone(), size: record.size, checksum: Some(checksum) })
    };
    let files: Vec<_> = meta.files.iter().map(file).collect::<Option<_>>()?;
    (!files.is_empty()).then_some(files)
}

fn compare(dir: &Path, file: &RepoFile, check: &Check, closing: &CancellationToken) -> Result<()> {
    let before = check.checked_bytes.load(Relaxed);
    if !storage::is_safe_path(&file.path) {
        return Err(Error::internal("The model's .hoard.json lists an unusable path"));
    }
    let path = dir.join(&file.path);
    let problem = find_problem(&path, file, closing, |read| {
        check.checked_bytes.fetch_add(read, Relaxed);
    });
    // A disk that can't read a file any more is exactly what this is looking for.
    let issue = match problem {
        Err(_) if closing.is_cancelled() => return Err(Error::internal("Hoard is stopping")),
        Err(err) => {
            tracing::warn!("can't read {}: {err}", path.display());
            Some("changed or corrupted")
        }
        Ok(issue) => issue,
    };
    if let Some(issue) = issue {
        check.view.lock().unwrap().problems.push(Problem { path: file.path.clone(), issue });
    }
    check.checked_bytes.store(before + file.size, Relaxed);
    Ok(())
}
