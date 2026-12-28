//! Download jobs: starting, progress, stopping, and recording how they ended.
//!
//! Jobs live in memory only: a restart forgets them. What's on disk stays, and `.hoard.json` says
//! whether a model is complete, so starting an unfinished one again resumes it.

use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};

use chrono::{SecondsFormat, Utc};
use futures_util::stream::{self, StreamExt};
use serde::Serialize;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::{
    checksum::Checksum,
    config::Config,
    download::{self, Fetch, Stop},
    error::{Error, Result, blocking},
    hub::{Hub, ModelInfo, RepoFile},
    selection,
    storage::{self, FileRecord, Meta},
};

/// Files downloaded at the same time, per job.
const FILE_WORKERS: usize = 4;
/// How often finished files are noted in `.hoard.json` while a download runs.
const SAVE_EVERY: Duration = Duration::from_secs(2);
/// How long Stop waits for the job to wind down before answering.
const STOP_WAIT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Debug)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Downloading,
    Done,
    Cancelled,
    Error,
}

#[derive(Clone)]
struct State {
    status: Status,
    error: Option<String>,
    finished_at: Option<String>,
}

pub struct Job {
    id: String,
    repo_id: String,
    name: String,
    revision: String,
    sha: String,
    include: Option<Vec<String>>,
    files: Vec<RepoFile>,
    /// Bytes on disk, per file.
    done: Vec<Arc<AtomicU64>>,
    total_bytes: u64,
    started_at: String,
    state: watch::Sender<State>,
    cancel: CancellationToken,
}

/// A job as the API shows it.
#[derive(Serialize)]
pub struct JobView {
    id: String,
    repo_id: String,
    name: String,
    revision: String,
    sha: String,
    include: Option<Vec<String>>,
    file_count: usize,
    total_bytes: u64,
    done_bytes: u64,
    status: Status,
    error: Option<String>,
    started_at: String,
    finished_at: Option<String>,
}

impl Job {
    fn status(&self) -> Status {
        self.state.borrow().status
    }

    fn view(&self) -> JobView {
        let state = self.state.borrow().clone();
        JobView {
            id: self.id.clone(),
            repo_id: self.repo_id.clone(),
            name: self.name.clone(),
            revision: self.revision.clone(),
            sha: self.sha.clone(),
            include: self.include.clone(),
            file_count: self.files.len(),
            total_bytes: self.total_bytes,
            done_bytes: self.done.iter().map(|d| d.load(Relaxed)).sum(),
            status: state.status,
            error: state.error,
            started_at: self.started_at.clone(),
            finished_at: state.finished_at,
        }
    }
}

fn now() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Secs, false)
}

// ---------- one thing at a time per model folder ----------

#[derive(Clone, Copy, PartialEq)]
enum Use {
    Download,
    Delete,
}

type InUse = Arc<Mutex<HashMap<String, Use>>>;

/// Holds a model folder for one download or delete. Released when dropped, however that ends.
struct Claim {
    name: String,
    in_use: InUse,
}

impl Drop for Claim {
    fn drop(&mut self) {
        self.in_use.lock().unwrap().remove(&self.name);
    }
}

// ---------- jobs ----------

pub struct Jobs {
    config: Arc<Config>,
    hub: Arc<Hub>,
    /// Oldest first.
    list: Mutex<Vec<Arc<Job>>>,
    in_use: InUse,
}

impl Jobs {
    pub fn new(config: Arc<Config>, hub: Arc<Hub>) -> Self {
        Self { config, hub, list: Mutex::default(), in_use: InUse::default() }
    }

    fn claim(&self, name: &str, purpose: Use) -> Result<Claim> {
        let mut in_use = self.in_use.lock().unwrap();
        match (in_use.get(name), purpose) {
            (None, _) => {
                in_use.insert(name.to_owned(), purpose);
                Ok(Claim { name: name.to_owned(), in_use: self.in_use.clone() })
            }
            (Some(Use::Download), Use::Download) => Err(Error::conflict("This model is already downloading")),
            (Some(Use::Download), Use::Delete) => Err(Error::conflict("Stop the running download first")),
            (Some(Use::Delete), _) => Err(Error::conflict("This model is being deleted")),
        }
    }

    pub fn is_downloading(&self, name: &str) -> bool {
        self.in_use.lock().unwrap().get(name) == Some(&Use::Download)
    }

    /// Newest first.
    pub fn all(&self) -> Vec<JobView> {
        self.list.lock().unwrap().iter().rev().map(|j| j.view()).collect()
    }

    pub fn clear_finished(&self) {
        self.list.lock().unwrap().retain(|j| j.status() == Status::Downloading);
    }

    /// Stop a download and wait until it has actually stopped.
    pub async fn cancel(&self, id: &str) -> Result<()> {
        let job = self.list.lock().unwrap().iter().find(|j| j.id == id).cloned();
        let job = job.ok_or_else(|| Error::not_found("No such download"))?;
        job.cancel.cancel();
        let mut state = job.state.subscribe();
        let _ = tokio::time::timeout(STOP_WAIT, state.wait_for(|s| s.status != Status::Downloading)).await;
        Ok(())
    }

    /// Stop everything, so every folder is left in a tidy state before the server exits.
    pub async fn shut_down(&self) {
        let running: Vec<_> = self.all().into_iter().filter(|j| j.status == Status::Downloading).collect();
        futures_util::future::join_all(running.iter().map(|j| self.cancel(&j.id))).await;
    }

    pub async fn delete(&self, name: &str) -> Result<()> {
        let path = storage::existing_model_dir(&self.config.models_dir, name)?;
        let claim = self.claim(name, Use::Delete)?;
        blocking(move || {
            let _claim = claim;
            // For a symlink, remove only the link: what it points to isn't inside the models folder.
            let result = if path.is_symlink() { fs::remove_file(&path) } else { fs::remove_dir_all(&path) };
            result.map_err(|e| Error::io("delete", &path, e))
        })
        .await
    }

    pub async fn start(&self, repo_id: &str, revision: &str, include: Option<Vec<String>>) -> Result<JobView> {
        if include.as_ref().is_some_and(Vec::is_empty) {
            return Err(Error::bad_request("No files selected"));
        }
        let info = self.hub.model_info(repo_id, revision).await?;
        let name = storage::folder_for(&info.id);
        let claim = self.claim(&name, Use::Download)?;

        let (models_dir, revision) = (self.config.models_dir.clone(), revision.to_owned());
        let plan = blocking(move || Plan::prepare(&models_dir, info, revision, include)).await?;

        let job = Arc::new(Job {
            id: uuid::Uuid::new_v4().simple().to_string()[..8].to_owned(),
            repo_id: plan.meta.repo_id.clone(),
            name,
            revision: plan.meta.revision.clone(),
            sha: plan.sha.clone(),
            include: plan.meta.include.clone(),
            total_bytes: plan.files.iter().map(|f| f.size).sum(),
            done: plan.present.iter().map(|&n| Arc::new(AtomicU64::new(n))).collect(),
            files: plan.files,
            started_at: now(),
            state: watch::Sender::new(State { status: Status::Downloading, error: None, finished_at: None }),
            cancel: CancellationToken::new(),
        });
        self.list.lock().unwrap().push(job.clone());
        let view = job.view();
        tracing::info!("{}: downloading {} files at {}", job.repo_id, job.files.len(), job.sha);

        let run = Run {
            job: job.clone(),
            hub: self.hub.clone(),
            retry_delay: self.config.retry_delay,
            dir: plan.dir,
            created_dir: plan.created_dir,
            previous: plan.previous,
            meta: Mutex::new((plan.meta, Instant::now())),
            changed: AtomicBool::new(false),
        };
        let work = tokio::spawn(run.run());
        tokio::spawn(async move {
            // Even a crash in the worker ends the job, so it can never hang on "downloading".
            let (status, error) = match work.await {
                Ok(Ok(())) => (Status::Done, None),
                Ok(Err(Stop::Cancelled)) => (Status::Cancelled, None),
                Ok(Err(Stop::Failed(message))) => (Status::Error, Some(message)),
                Err(crash) => (Status::Error, Some(format!("Internal error: {crash}"))),
            };
            tracing::info!("{}: {status:?} {}", job.repo_id, error.as_deref().unwrap_or(""));
            drop(claim); // first, so whoever sees the new status can act on the folder
            job.state.send_replace(State { status, error, finished_at: Some(now()) });
        });
        Ok(view)
    }
}

// ---------- before the download ----------

struct Plan {
    dir: PathBuf,
    created_dir: bool,
    sha: String,
    files: Vec<RepoFile>,
    /// Bytes already on disk, per file.
    present: Vec<u64>,
    previous: Option<Meta>,
    meta: Meta,
}

impl Plan {
    /// Work out what to fetch, check that it fits, and mark the model as unfinished.
    fn prepare(models_dir: &Path, info: ModelInfo, revision: String, include: Option<Vec<String>>) -> Result<Self> {
        if !info.files.iter().any(|f| selection::selected(&f.path, include.as_deref())) {
            return Err(Error::bad_request("No files in this repo match the selection"));
        }
        let dir = models_dir.join(storage::folder_for(&info.id));
        let previous = storage::read_meta(&dir);
        let include = match &previous {
            // "a__b/c" and "a/b__c" would share a folder.
            Some(meta) if meta.repo_id != info.id => {
                return Err(Error::conflict(format!("The folder {} already holds {}", dir.display(), meta.repo_id)));
            }
            Some(meta) => selection::merge(meta.include.as_deref(), include.as_deref()),
            None => include,
        };
        let gated = info.is_gated();
        let files: Vec<_> =
            info.files.into_iter().filter(|f| selection::selected(&f.path, include.as_deref())).collect();

        let created_dir = !dir.exists();
        fs::create_dir_all(&dir).map_err(|e| Error::io("write to", &dir, e))?;

        let old = previous.clone().unwrap_or_default();
        let meta = Meta {
            repo_id: info.id,
            revision,
            sha: Some(info.sha.clone()),
            include,
            license: info.license,
            pipeline_tag: info.pipeline_tag,
            library_name: info.library_name,
            gated,
            downloaded_at: old.downloaded_at,
            complete: false,
            files: old.files,
            extra: old.extra,
        };
        let present: Vec<u64> = files.iter().map(|f| download::bytes_present(&dir, &info.sha, f)).collect();

        let ready = check_space(&dir, &files, &present)
            .and_then(|()| storage::write_meta(&dir, &meta).map_err(|e| Error::io("write to", &dir, e)));
        if let Err(err) = ready {
            if created_dir {
                let _ = fs::remove_dir(&dir); // only succeeds while it's empty
            }
            return Err(err);
        }
        Ok(Self { dir, created_dir, sha: info.sha, files, present, previous, meta })
    }
}

fn check_space(dir: &Path, files: &[RepoFile], present: &[u64]) -> Result<()> {
    let needed: u64 = files.iter().zip(present).map(|(f, have)| f.size - have).sum();
    let free = storage::disk_usage(dir)?.free;
    if needed <= free {
        return Ok(());
    }
    let gb = |bytes: u64| bytes as f64 / f64::from(1 << 30);
    Err(Error::new(
        axum::http::StatusCode::INSUFFICIENT_STORAGE,
        format!("Not enough space: this needs {:.1} GB more and {:.1} GB is free", gb(needed), gb(free)),
    ))
}

// ---------- the download itself ----------

struct Run {
    job: Arc<Job>,
    hub: Arc<Hub>,
    retry_delay: Duration,
    dir: PathBuf,
    created_dir: bool,
    previous: Option<Meta>,
    /// What goes into `.hoard.json`, and when it was last saved.
    meta: Mutex<(Meta, Instant)>,
    /// Has any file been put in place?
    changed: AtomicBool,
}

impl Run {
    async fn run(self) -> Result<(), Stop> {
        let result = self.fetch_all().await;
        let failed = |e: Error| Stop::Failed(e.message);
        blocking(move || Ok(self.wrap_up(result))).await.map_err(failed)?
    }

    async fn fetch_all(&self) -> Result<(), Stop> {
        let files = 0..self.job.files.len();
        let mut work = stream::iter(files.map(|i| self.fetch_one(i))).buffer_unordered(FILE_WORKERS);
        while let Some(result) = work.next().await {
            if let Err(stop) = result {
                // Let the other files write down what they have before reporting.
                self.job.cancel.cancel();
                while work.next().await.is_some() {}
                return Err(stop);
            }
        }
        Ok(())
    }

    async fn fetch_one(&self, index: usize) -> Result<(), Stop> {
        let (file, done) = (&self.job.files[index], &self.job.done[index]);
        if self.job.cancel.is_cancelled() {
            return Err(Stop::Cancelled);
        }
        if !self.already_have(file).await? {
            let fetch = Fetch {
                hub: &self.hub,
                repo_id: &self.job.repo_id,
                sha: &self.job.sha,
                model_dir: &self.dir,
                retry_delay: self.retry_delay,
                cancel: &self.job.cancel,
            };
            fetch.run(file, done).await?;
            self.changed.store(true, Relaxed);
        }
        done.store(file.size, Relaxed);
        self.record(file).await
    }

    /// Is the right version of this file on disk? Trusts the checksum noted when Hoard saved it,
    /// and reads the file if there's none (older versions, or copied in by hand).
    async fn already_have(&self, file: &RepoFile) -> Result<bool, Stop> {
        let path = self.dir.join(&file.path);
        let known = self.meta.lock().unwrap().0.files.get(&file.path) == Some(&record_of(file));
        let (owned, cancel) = (file.clone(), self.job.cancel.clone());
        let have = tokio::task::spawn_blocking(move || {
            if known && fs::metadata(&path).is_ok_and(|m| m.is_file() && m.len() == owned.size) {
                return Ok(true);
            }
            download::is_intact(&path, &owned, &cancel)
        });
        match have.await {
            _ if self.job.cancel.is_cancelled() => Err(Stop::Cancelled),
            Ok(Ok(have)) => Ok(have),
            Ok(Err(err)) => Err(Stop::Failed(format!("Can't read {}: {err}", file.path))),
            Err(err) => Err(Stop::Failed(format!("Internal error: {err}"))),
        }
    }

    async fn record(&self, file: &RepoFile) -> Result<(), Stop> {
        let snapshot = {
            let mut guard = self.meta.lock().unwrap();
            let (meta, saved_at) = &mut *guard;
            meta.files.insert(file.path.clone(), record_of(file));
            if saved_at.elapsed() < SAVE_EVERY {
                return Ok(());
            }
            *saved_at = Instant::now();
            meta.clone()
        };
        let dir = self.dir.clone();
        blocking(move || storage::write_meta(&dir, &snapshot).map_err(|e| Error::io("write to", &dir, e)))
            .await
            .map_err(|e| Stop::Failed(e.message))
    }

    /// Record how it ended.
    fn wrap_up(self, result: Result<(), Stop>) -> Result<(), Stop> {
        let (mut meta, _) = self.meta.into_inner().unwrap();
        let dir = &self.dir;
        let untouched = !self.changed.load(Relaxed);

        if result.is_ok() {
            meta.complete = true;
            meta.downloaded_at = Some(now());
        } else if untouched
            && self.created_dir
            && storage::partial_bytes(dir) == 0
            && storage::list_files(dir).is_empty()
        {
            // Nothing was saved (a gated model, say), so don't leave an empty model on the shelf.
            let _ = fs::remove_dir_all(dir);
            return result;
        } else if untouched && let Some(previous) = self.previous.filter(|m| m.complete) {
            // The model is still exactly what it was before.
            meta = previous;
        }

        let saved = storage::write_meta(dir, &meta);
        if result.is_ok() {
            saved.map_err(|e| Stop::Failed(format!("Downloaded, but can't write to {}: {e}", dir.display())))?;
            storage::clean_parts(dir);
        } else if let Err(err) = saved {
            tracing::warn!("can't write to {}: {err}", dir.display());
        }
        result
    }
}

fn record_of(file: &RepoFile) -> FileRecord {
    FileRecord { size: file.size, checksum: file.checksum.as_ref().map(Checksum::to_string) }
}
