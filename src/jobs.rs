//! Download jobs.
//!
//! ```text
//! queued ──▶ downloading ──▶ done
//!               │  ▲
//!               ▼  │   (network trouble: tried again after 15 s, 1 min and 5 min)
//!            retrying
//!               │
//!               ▼
//!        error / cancelled
//! ```
//!
//! At most MAX_PARALLEL_DOWNLOADS run at once; the rest wait in order. The list is saved to
//! CONFIG_DIR/jobs.json, and unfinished downloads continue by themselves after a restart.
//! While a download is unfinished, the model's `.hoard.json` says `"incomplete": true`.

use std::{
    collections::{BTreeMap, HashMap},
    fs,
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
    },
    task::Poll,
    time::{Duration, Instant},
};

use axum::http::StatusCode;
use chrono::{DateTime, SecondsFormat, Utc};
use futures_util::stream::{self, StreamExt};
use serde::{Deserialize, Serialize};
use tokio::sync::{AcquireError, OwnedSemaphorePermit, Semaphore, watch};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

use crate::{
    claims::{Claim, Claims, Use},
    config::Config,
    download::{self, Fetch, Stop},
    error::{Error, Result, blocking},
    hub::{Hub, ModelInfo, RepoFile},
    selection,
    storage::{self, FileRecord, Meta, Shelf, human},
    verify::Checks,
    versions,
};

/// Files downloaded at the same time, per job.
const FILE_WORKERS: usize = 4;
/// Waits before each automatic retry of a whole job, in units of `Config::retry_delay` (seconds).
const RETRY_WAITS: [u32; 3] = [15, 60, 300];
/// Finished jobs kept in the list.
const HISTORY_LIMIT: usize = 50;
/// How often finished files are noted in `.hoard.json` while a download runs.
const SAVE_EVERY: Duration = Duration::from_secs(2);
/// How often to look whether something else is filling the disk.
const DISK_CHECK_EVERY: Duration = Duration::from_secs(2);
/// How long Stop, and a server shutdown, wait for downloads to wind down.
const STOP_WAIT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Debug)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Queued,
    Downloading,
    Retrying,
    Done,
    Cancelled,
    Error,
}

impl Status {
    fn is_active(self) -> bool {
        matches!(self, Self::Queued | Self::Downloading | Self::Retrying)
    }
}

#[derive(Clone, Debug)]
struct State {
    status: Status,
    attempt: u32,
    error: Option<String>,
    retry_at: Option<String>,
    finished_at: Option<String>,
}

pub struct Job {
    id: String,
    name: String,
    /// What becomes `.hoard.json`, as planned when the job was made.
    meta: Meta,
    sha: String,
    files: Vec<RepoFile>,
    /// Files to fetch anew even if they look right (Repair).
    again: Vec<String>,
    file_count: usize,
    total_bytes: u64,
    needed_bytes: u64,
    /// Bytes on disk, per file.
    done: Vec<Arc<AtomicU64>>,
    started_at: String,
    state: watch::Sender<State>,
    cancel: CancellationToken,
}

/// A job as the API shows it.
#[derive(Serialize, Deserialize)]
pub struct JobView {
    id: String,
    pub repo_id: String,
    pub name: String,
    pub revision: String,
    pub sha: String,
    include: Option<Vec<String>>,
    file_count: usize,
    total_bytes: u64,
    needed_bytes: u64,
    done_bytes: u64,
    status: Status,
    attempt: u32,
    error: Option<String>,
    retry_at: Option<String>,
    started_at: String,
    finished_at: Option<String>,
    /// Stays at `sha`, so resuming it must too.
    #[serde(default)]
    pinned: bool,
}

/// A job in jobs.json. The extra fields are only needed to continue it.
#[derive(Serialize, Deserialize)]
struct SavedJob {
    #[serde(flatten)]
    view: JobView,
    #[serde(default)]
    unfinished: Option<Unfinished>,
}

#[derive(Serialize, Deserialize)]
struct Unfinished {
    meta: Meta,
    files: Vec<RepoFile>,
    again: Vec<String>,
}

impl Job {
    fn status(&self) -> Status {
        self.state.borrow().status
    }

    fn set(&self, change: impl FnOnce(&mut State)) {
        self.state.send_modify(change);
    }

    fn done_bytes(&self) -> u64 {
        self.done.iter().map(|d| d.load(Relaxed)).sum()
    }

    /// Bytes this job may still write.
    fn remaining(&self) -> u64 {
        self.total_bytes.saturating_sub(self.done_bytes())
    }

    fn view(&self) -> JobView {
        let state = self.state.borrow().clone();
        JobView {
            id: self.id.clone(),
            repo_id: self.meta.repo_id.clone(),
            name: self.name.clone(),
            revision: self.meta.revision.clone(),
            sha: self.sha.clone(),
            include: self.meta.include.clone(),
            file_count: self.file_count,
            total_bytes: self.total_bytes,
            needed_bytes: self.needed_bytes,
            done_bytes: self.done_bytes(),
            status: state.status,
            attempt: state.attempt,
            error: state.error,
            retry_at: state.retry_at,
            started_at: self.started_at.clone(),
            finished_at: state.finished_at,
            pinned: self.meta.pinned,
        }
    }

    fn saved(&self) -> SavedJob {
        let unfinished = self.status().is_active().then(|| Unfinished {
            meta: self.meta.clone(),
            files: self.files.clone(),
            again: self.again.clone(),
        });
        SavedJob { view: self.view(), unfinished }
    }
}

fn timestamp(time: DateTime<Utc>) -> String {
    time.to_rfc3339_opts(SecondsFormat::Secs, false)
}

fn now() -> String {
    timestamp(Utc::now())
}

/// What to download.
#[derive(Default)]
pub struct Request<'a> {
    pub repo_id: &'a str,
    /// The model's folder, if it's already on the shelf. Its repo may have been renamed since.
    pub folder: Option<&'a str>,
    /// The branch to follow.
    pub revision: &'a str,
    pub include: Option<Vec<String>>,
    /// Take this commit instead of the branch's latest.
    pub commit: Option<&'a str>,
    /// Someone picked that commit, so pin it: otherwise the next update would undo the choice.
    pub pinned: bool,
    /// Keep the version this replaces? None means KEEP_VERSIONS decides.
    pub keep: Option<bool>,
    /// Files to fetch anew. The old ones stay until their replacements are verified.
    pub again: Vec<String>,
}

/// What an update would do.
#[derive(Serialize)]
pub struct Changes {
    /// The commit it would download.
    pub sha: String,
    /// False if Hoard doesn't know which files it has (models saved before version 1.0).
    /// The lists are empty then.
    known: bool,
    added: Vec<Change>,
    changed: Vec<Change>,
    removed: Vec<Change>,
    /// What isn't on disk yet, not even in an old version.
    download_bytes: u64,
}

#[derive(Serialize)]
struct Change {
    path: String,
    /// In the new version, or the last one if the file is gone.
    size: u64,
    /// The size it has now, if it's changed.
    #[serde(skip_serializing_if = "Option::is_none")]
    old_size: Option<u64>,
}

pub struct Jobs {
    config: Arc<Config>,
    hub: Arc<Hub>,
    shelf: Arc<Shelf>,
    checks: Arc<Checks>,
    claims: Claims,
    /// Oldest first.
    list: Mutex<Vec<Arc<Job>>>,
    slots: Arc<Semaphore>,
    file: PathBuf,
    saving: Mutex<()>,
    /// Cancelled at shutdown. From then on jobs.json stays as it is, so the downloads it lists as
    /// unfinished continue after the next start.
    closing: CancellationToken,
    tasks: TaskTracker,
}

impl Jobs {
    pub fn new(
        config: Arc<Config>,
        hub: Arc<Hub>,
        shelf: Arc<Shelf>,
        checks: Arc<Checks>,
        claims: Claims,
        closing: CancellationToken,
    ) -> Self {
        Self {
            hub,
            shelf,
            checks,
            claims,
            list: Mutex::default(),
            slots: Arc::new(Semaphore::new(config.max_parallel_downloads)),
            file: config.config_dir.join("jobs.json"),
            saving: Mutex::default(),
            closing,
            tasks: TaskTracker::new(),
            config,
        }
    }

    // ---------- the list ----------

    /// Newest first.
    pub fn all(&self) -> Vec<JobView> {
        self.list.lock().unwrap().iter().rev().map(|j| j.view()).collect()
    }

    pub fn clear_finished(self: &Arc<Self>) {
        self.list.lock().unwrap().retain(|j| j.status().is_active());
        self.save();
    }

    /// Stop a download and wait until it has actually stopped.
    pub async fn cancel(&self, id: &str) -> Result<()> {
        let job = self.list.lock().unwrap().iter().find(|j| j.id == id).cloned();
        let job = job.ok_or_else(|| Error::not_found("No such download"))?;
        job.cancel.cancel();
        let mut state = job.state.subscribe();
        let _ = tokio::time::timeout(STOP_WAIT, state.wait_for(|s| !s.status.is_active())).await;
        Ok(())
    }

    // ---------- starting ----------

    pub async fn start(self: &Arc<Self>, request: Request<'_>) -> Result<JobView> {
        if request.include.as_ref().is_some_and(Vec::is_empty) {
            return Err(Error::bad_request("No files selected"));
        }
        let info = self.hub.model_info(request.repo_id, request.commit.unwrap_or(request.revision)).await?;
        let name = match request.folder {
            Some(folder) => folder.to_owned(),
            None => {
                let (shelf, id) = (self.shelf.clone(), info.id.clone());
                blocking(move || Ok(shelf.folder_of(&id))).await?
            }
        };
        let claim = self.claims.claim(&name, Use::Download)?;

        let dir = self.config.models_dir.join(&name);
        let (shelf, wish) = (self.shelf.clone(), Wish::from(request));
        let (job, free) = blocking(move || Ok((plan(&dir, name, info, wish)?, shelf.disk()?.free))).await?;

        let job = Arc::new(job);
        {
            let mut list = self.list.lock().unwrap();
            let pending = list.iter().filter(|j| j.status().is_active()).map(|j| j.remaining()).sum();
            check_space(job.needed_bytes, pending, free, self.config.min_free_bytes)?;
            list.push(job.clone());
        }
        self.checks.forget(&job.name);
        self.launch(job.clone(), claim).await;
        self.save();
        Ok(job.view())
    }

    /// What updating a model on the shelf would change. Downloads nothing.
    pub async fn preview(&self, folder: &str, meta: Meta) -> Result<Changes> {
        let info = self.hub.model_info(&meta.repo_id, &meta.revision).await?;
        let (dir, name) = (self.config.models_dir.join(folder), folder.to_owned());
        blocking(move || {
            let wish = Wish { revision: meta.revision, include: meta.include, folder_known: true, ..Wish::default() };
            let job = plan(&dir, name, info, wish)?;
            Ok(Changes::between(&meta.files, &job))
        })
        .await
    }

    /// Get in line for a slot, and run the job in the background once it's its turn.
    async fn launch(self: &Arc<Self>, job: Arc<Job>, claim: Claim) {
        let turn = Turn::take(self.slots.clone()).await;
        if matches!(turn, Turn::Now(_)) {
            job.set(|s| s.status = Status::Downloading);
        }
        let jobs = self.clone();
        self.tasks.spawn(async move {
            let work = tokio::spawn({
                let (jobs, job) = (jobs.clone(), job.clone());
                async move { jobs.work(&job, turn).await }
            });
            // Even a crash in the worker ends the job, so it can never hang on "downloading".
            let (status, error) = match work.await {
                Ok(Ok(())) => (Status::Done, None),
                Ok(Err(Stop::Cancelled)) => (Status::Cancelled, None),
                Ok(Err(Stop::Failed { message, .. })) => (Status::Error, Some(message)),
                Err(crash) => (Status::Error, Some(format!("Internal error: {crash}"))),
            };
            jobs.shelf.forget(&job.name);
            drop(claim); // before the new status, so whoever sees it can act on the folder
            if jobs.closing.is_cancelled() && status != Status::Done {
                return;
            }
            tracing::info!("{}: {status:?} {}", job.meta.repo_id, error.as_deref().unwrap_or(""));
            job.set(|s| {
                *s = State { status, attempt: s.attempt, error, retry_at: None, finished_at: Some(now()) };
            });
            jobs.save();
        });
    }

    // ---------- running ----------

    async fn work(self: &Arc<Self>, job: &Arc<Job>, turn: Turn) -> Result<(), Stop> {
        let _slot = tokio::select! {
            biased;
            () = job.cancel.cancelled() => return Err(Stop::Cancelled),
            slot = turn.wait() => slot.map_err(|e| Stop::failed(e.to_string()))?,
        };
        let run = {
            let (jobs, job) = (self.clone(), job.clone());
            blocking(move || Run::begin(jobs, job)).await.map_err(|e| Stop::failed(e.message))?
        };
        tracing::info!("{}: downloading {} files at {}", job.meta.repo_id, job.file_count, job.sha);

        let mut waits = RETRY_WAITS.iter();
        let result = loop {
            job.set(|s| {
                *s = State {
                    status: Status::Downloading,
                    attempt: s.attempt + 1,
                    error: None,
                    retry_at: None,
                    finished_at: None,
                };
            });
            self.save();
            let result = run.fetch_all().await;
            let Err(Stop::Failed { message, retry: true }) = &result else { break result };
            let Some(&wait) = waits.next() else { break result };

            let wait = self.config.retry_delay * wait;
            tracing::warn!("{}: {message}; trying again in {wait:?}", job.meta.repo_id);
            job.set(|s| {
                s.status = Status::Retrying;
                s.error = Some(message.clone());
                s.retry_at = Some(timestamp(Utc::now() + wait));
            });
            self.save();
            tokio::select! {
                () = tokio::time::sleep(wait) => {}
                () = job.cancel.cancelled() => break Err(Stop::Cancelled),
            }
        };
        blocking(move || Ok(run.wrap_up(result))).await.map_err(|e| Stop::failed(e.message))?
    }

    // ---------- saving and restoring the list ----------

    /// Write the list to disk in the background.
    fn save(self: &Arc<Self>) {
        let jobs = self.clone();
        tokio::task::spawn_blocking(move || jobs.save_now());
    }

    fn save_now(&self) {
        // The lock comes first, so the last write always holds the newest state.
        let _saving = self.saving.lock().unwrap();
        if self.closing.is_cancelled() {
            return;
        }
        let saved: Vec<_> = {
            let mut list = self.list.lock().unwrap();
            let finished = list.iter().filter(|j| !j.status().is_active()).count();
            let mut surplus = finished.saturating_sub(HISTORY_LIMIT);
            list.retain(|j| {
                let drop = surplus > 0 && !j.status().is_active();
                surplus -= usize::from(drop);
                !drop
            });
            list.iter().map(|j| j.saved()).collect()
        };
        let written = serde_json::to_vec(&saved).map_err(std::io::Error::from).and_then(|json| {
            fs::create_dir_all(&self.config.config_dir)?;
            storage::write_atomic(&self.file, &json, 0o600)
        });
        if let Err(err) = written {
            tracing::error!("Couldn't save the download list to {}: {err}", self.file.display());
        }
    }

    /// Load the saved list at startup and continue unfinished downloads from where they stopped.
    pub async fn restore(self: &Arc<Self>) {
        let saved: Vec<serde_json::Value> = match fs::read(&self.file) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(err) => {
                tracing::error!("Couldn't read the download list {}: {err}", self.file.display());
                Vec::new()
            }
            Ok(json) => serde_json::from_slice(&json).unwrap_or_else(|err| {
                tracing::error!("Couldn't read the download list {}: {err}", self.file.display());
                Vec::new()
            }),
        };
        for entry in saved {
            match serde_json::from_value(entry) {
                Ok(saved) => self.restore_one(saved).await,
                Err(err) => tracing::warn!("Skipping a saved download Hoard can't read: {err}"),
            }
        }
        for folder in self.shelf.folders() {
            let freed = storage::clean_legacy_parts(&folder);
            if freed > 0 {
                tracing::info!("Removed {} of unusable partial files from {}", human(freed), folder.display());
            }
        }
        self.save();
    }

    async fn restore_one(self: &Arc<Self>, saved: SavedJob) {
        let SavedJob { view, unfinished } = saved;
        let state = State {
            status: view.status,
            attempt: view.attempt,
            error: view.error.clone(),
            retry_at: None,
            finished_at: view.finished_at.clone(),
        };
        if !view.status.is_active() {
            let job = Job::restored(view, None, state);
            self.list.lock().unwrap().push(Arc::new(job));
            return;
        }
        let Some(unfinished) = unfinished else { return };
        let dir = self.config.models_dir.join(&view.name);
        // A job that has run made its folder; if that's gone, it was deleted while Hoard was
        // stopped. A job still waiting in the queue hasn't made one yet.
        let has_run = view.status != Status::Queued || view.attempt > 0;
        if has_run && !dir.is_dir() {
            tracing::info!("Not continuing the download of {}: its folder was deleted", view.repo_id);
            return;
        }
        let Ok(claim) = self.claims.claim(&view.name, Use::Download) else { return };
        tracing::info!("Continuing the download of {}", view.repo_id);
        let mut job = Job::restored(view, Some(unfinished), State { status: Status::Queued, error: None, ..state });
        job.done = present(&dir, &job.sha, &job.files, &job.again);
        let job = Arc::new(job);
        self.list.lock().unwrap().push(job.clone());
        self.launch(job, claim).await;
    }

    /// Stop every download for a server shutdown. The saved list keeps them as unfinished.
    pub async fn shut_down(self: &Arc<Self>) {
        self.save_now();
        {
            let _saving = self.saving.lock().unwrap(); // no write is under way
            self.closing.cancel();
        }
        for job in self.list.lock().unwrap().iter() {
            job.cancel.cancel();
        }
        self.tasks.close();
        if tokio::time::timeout(STOP_WAIT, self.tasks.wait()).await.is_err() {
            tracing::warn!("some downloads didn't stop in time");
        }
    }
}

impl Job {
    fn restored(view: JobView, unfinished: Option<Unfinished>, state: State) -> Self {
        let Unfinished { meta, files, again } = unfinished.unwrap_or_else(|| Unfinished {
            // A finished job is only shown.
            meta: Meta { repo_id: view.repo_id, revision: view.revision, include: view.include, ..Meta::default() },
            files: Vec::new(),
            again: Vec::new(),
        });
        Self {
            id: view.id,
            name: view.name,
            meta,
            sha: view.sha,
            files,
            again,
            file_count: view.file_count,
            total_bytes: view.total_bytes,
            needed_bytes: view.needed_bytes,
            done: vec![Arc::new(AtomicU64::new(view.done_bytes))],
            started_at: view.started_at,
            state: watch::Sender::new(state),
            cancel: CancellationToken::new(),
        }
    }
}

// ---------- waiting in line ----------

type Permit = Result<OwnedSemaphorePermit, AcquireError>;

/// A place in line for a download slot.
enum Turn {
    Now(Permit),
    Later(Pin<Box<dyn Future<Output = Permit> + Send>>),
}

impl Turn {
    /// The semaphore serves whoever asked first, so ask right away rather than when the
    /// job's own task happens to run.
    async fn take(slots: Arc<Semaphore>) -> Self {
        let mut turn: Pin<Box<dyn Future<Output = Permit> + Send>> = Box::pin(slots.acquire_owned());
        match std::future::poll_fn(|cx| Poll::Ready(turn.as_mut().poll(cx))).await {
            Poll::Ready(permit) => Self::Now(permit),
            Poll::Pending => Self::Later(turn),
        }
    }

    async fn wait(self) -> Permit {
        match self {
            Self::Now(permit) => permit,
            Self::Later(turn) => turn.await,
        }
    }
}

// ---------- before the download ----------

/// Refuse a download that would eat into the reserve. `pending` is what other downloads still need.
fn check_space(needed: u64, pending: u64, free: u64, reserve: u64) -> Result<()> {
    if needed == 0 || needed + pending <= free.saturating_sub(reserve) {
        return Ok(());
    }
    let others = if pending > 0 { format!(", plus {} for other downloads", human(pending)) } else { String::new() };
    Err(Error::new(
        StatusCode::INSUFFICIENT_STORAGE,
        format!(
            "Not enough space: this needs {}{others}, and {} is free (Hoard keeps {} spare).",
            human(needed),
            human(free),
            human(reserve)
        ),
    ))
}

/// The parts of a request that matter once the repo's files are known.
#[derive(Default)]
struct Wish {
    revision: String,
    include: Option<Vec<String>>,
    again: Vec<String>,
    /// It's about a folder on the shelf, whose repo may have been renamed.
    folder_known: bool,
    exact_commit: bool,
    pinned: bool,
    keep: Option<bool>,
}

impl From<Request<'_>> for Wish {
    fn from(request: Request<'_>) -> Self {
        Self {
            revision: request.revision.to_owned(),
            include: request.include,
            again: request.again,
            folder_known: request.folder.is_some(),
            exact_commit: request.commit.is_some(),
            pinned: request.pinned,
            keep: request.keep,
        }
    }
}

/// Work out what to fetch. Changes nothing yet.
fn plan(dir: &Path, name: String, info: ModelInfo, wish: Wish) -> Result<Job> {
    let Wish { revision, include, again, .. } = wish;
    if !info.files.iter().any(|f| selection::selected(&f.path, include.as_deref())) {
        return Err(Error::bad_request("No files in this repo match the selection"));
    }
    let previous = storage::read_meta(dir);
    let include = match &previous {
        // "a__b/c" and "a/b__c" would share a folder.
        Some(meta) if meta.repo_id != info.id && !wish.folder_known => {
            return Err(Error::conflict(format!("The folder {name} already holds {}", meta.repo_id)));
        }
        Some(Meta { pinned: true, sha: Some(sha), .. }) if *sha != info.sha && !wish.exact_commit => {
            return Err(Error::conflict(format!(
                "This model is pinned to version {}, and this would replace it with a newer one. Unpin it in the \
                 library first.",
                sha.get(..7).unwrap_or(sha)
            )));
        }
        Some(meta) => selection::merge(meta.include.as_deref(), include.as_deref()),
        None => include,
    };
    let gated = info.is_gated();
    let files: Vec<_> = info
        .files
        .into_iter()
        .filter(|f| selection::selected(&f.path, include.as_deref()) || selection::always_saved(&f.path))
        .collect();
    let done = present(dir, &info.sha, &files, &again);
    let total_bytes: u64 = files.iter().map(|f| f.size).sum();
    let have: u64 = done.iter().map(|d| d.load(Relaxed)).sum();

    let old = previous.unwrap_or_default();
    // A pin and a note belong to a version. It may be the current one, or come back from the old ones.
    let same = if old.sha.as_ref() == Some(&info.sha) {
        Some((old.pinned, old.note))
    } else {
        versions::list(dir).into_iter().find(|v| v.sha == info.sha).map(|v| (v.meta.pinned, v.meta.note))
    };
    let (pinned, note) = same.unwrap_or_default();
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
        incomplete: true,
        mixed: false,
        kept_at: None,
        pinned: pinned || wish.pinned,
        note,
        keep: wish.keep.or(old.keep.filter(|_| old.incomplete)),
        files: old.files,
        extra: old.extra,
    };
    Ok(Job {
        id: uuid::Uuid::new_v4().simple().to_string()[..8].to_owned(),
        name,
        meta,
        sha: info.sha,
        file_count: files.len(),
        files,
        again,
        total_bytes,
        needed_bytes: total_bytes - have,
        done,
        started_at: now(),
        state: watch::Sender::new(State {
            status: Status::Queued,
            attempt: 0,
            error: None,
            retry_at: None,
            finished_at: None,
        }),
        cancel: CancellationToken::new(),
    })
}

fn records(files: &[RepoFile]) -> BTreeMap<String, FileRecord> {
    files.iter().map(|f| (f.path.clone(), FileRecord::from(f))).collect()
}

impl Changes {
    fn between(old: &BTreeMap<String, FileRecord>, job: &Job) -> Self {
        let mut changes = Self {
            sha: job.sha.clone(),
            known: !old.is_empty(),
            added: Vec::new(),
            changed: Vec::new(),
            removed: Vec::new(),
            download_bytes: job.needed_bytes,
        };
        if !changes.known {
            return changes;
        }
        let new = records(&job.files);
        for (path, record) in &new {
            let before = old.get(path);
            let change = Change { path: path.clone(), size: record.size, old_size: before.map(|r| r.size) };
            match before {
                None => changes.added.push(change),
                Some(before) if before != record => changes.changed.push(change),
                Some(_) => {}
            }
        }
        let gone = old.iter().filter(|(path, _)| !new.contains_key(*path));
        changes.removed = gone.map(|(path, r)| Change { path: path.clone(), size: r.size, old_size: None }).collect();
        changes
    }
}

/// Bytes already on disk, per file.
fn present(dir: &Path, sha: &str, files: &[RepoFile], again: &[String]) -> Vec<Arc<AtomicU64>> {
    let known = storage::read_meta(dir).unwrap_or_default().files;
    let kept = versions::by_content(dir);
    let bytes = |f: &RepoFile| {
        let record = FileRecord::from(f);
        let replace = again.contains(&f.path);
        if !replace && kept.contains_key(&record) {
            return f.size;
        }
        // Another version of the file doesn't count, even if it has the same size.
        let outdated = known.get(&f.path).is_some_and(|r| *r != record);
        download::bytes_present(dir, sha, f, replace || outdated)
    };
    files.iter().map(|f| Arc::new(AtomicU64::new(bytes(f)))).collect()
}

// ---------- the download itself ----------

/// One job at work in its folder.
struct Run {
    jobs: Arc<Jobs>,
    job: Arc<Job>,
    dir: PathBuf,
    created_dir: bool,
    previous: Option<Meta>,
    /// What goes into `.hoard.json`, and when it was last saved.
    meta: Mutex<(Meta, Instant)>,
    /// Has any file been put in place?
    changed: AtomicBool,
    /// Where the version this one replaces was kept.
    kept: Option<PathBuf>,
    /// Files of all kept versions.
    kept_files: HashMap<FileRecord, PathBuf>,
}

impl Run {
    /// Mark the model as unfinished.
    fn begin(jobs: Arc<Jobs>, job: Arc<Job>) -> Result<Self> {
        let dir = jobs.config.models_dir.join(&job.name);
        let created_dir = !dir.exists();
        let previous = storage::read_meta(&dir);
        let mut meta = job.meta.clone();
        match &previous {
            // Continuing after a restart: the folder knows best which files are finished.
            Some(on_disk) if on_disk.incomplete && on_disk.sha == meta.sha => meta.files = on_disk.files.clone(),
            _ => meta.files.retain(|path, _| !job.again.contains(path)),
        }
        let mut kept = None;
        if let Some(old) = previous.as_ref().filter(|old| old.sha != meta.sha) {
            let wanted = old.pinned || meta.keep.unwrap_or(jobs.config.keep_versions != Some(0));
            // Nobody misses a version whose files are all in the new one, unless they marked it.
            let missed = old.pinned || old.note.is_some() || versions::loses_files(&old.files, &records(&job.files));
            if wanted && missed && versions::worth_keeping(old) {
                kept = Some(versions::keep(&dir, old)?);
            }
            meta.mixed = true;
        } else {
            meta.mixed = previous.as_ref().is_some_and(|old| old.mixed);
        }
        fs::create_dir_all(&dir)
            .and_then(|()| storage::write_meta(&dir, &meta))
            .map_err(|e| Error::io("write to", &dir, e))?;
        jobs.shelf.forget(&job.name);
        let meta = Mutex::new((meta, Instant::now()));
        let kept_files = versions::by_content(&dir);
        Ok(Self { jobs, job, dir, created_dir, previous, meta, changed: AtomicBool::new(false), kept, kept_files })
    }

    async fn fetch_all(&self) -> Result<(), Stop> {
        // Its own token, so one failed file can stop the others without ending the job.
        let cancel = self.job.cancel.child_token();
        let files = 0..self.job.files.len();
        let mut work = stream::iter(files.map(|i| self.fetch_one(i, &cancel))).buffer_unordered(FILE_WORKERS);
        let mut disk_check = tokio::time::interval(DISK_CHECK_EVERY);
        let stop = loop {
            tokio::select! {
                result = work.next() => match result {
                    None => return Ok(()),
                    Some(Ok(())) => {}
                    Some(Err(stop)) => break stop,
                },
                _ = disk_check.tick() => if let Some(stop) = self.disk_filling_up().await { break stop },
            }
        };
        // Let the other files write down what they have before reporting.
        cancel.cancel();
        while work.next().await.is_some() {}
        Err(stop)
    }

    /// Something else may be filling the disk too: stop before it's completely full.
    async fn disk_filling_up(&self) -> Option<Stop> {
        let floor = self.jobs.config.min_free_bytes / 2;
        let shelf = self.jobs.shelf.clone();
        let free = blocking(move || shelf.disk()).await.ok()?.free;
        (free < floor && self.job.remaining() > 0)
            .then(|| Stop::failed(format!("Stopped: less than {} left on the disk", human(floor))))
    }

    async fn fetch_one(&self, index: usize, cancel: &CancellationToken) -> Result<(), Stop> {
        let (file, done) = (&self.job.files[index], &self.job.done[index]);
        if cancel.is_cancelled() {
            return Err(Stop::Cancelled);
        }
        let have = self.already_have(file, cancel).await?;
        if !have && !self.reuse(file, cancel).await? {
            let fetch = Fetch {
                hub: &self.jobs.hub,
                repo_id: &self.job.meta.repo_id,
                sha: &self.job.sha,
                model_dir: &self.dir,
                retry_delay: self.jobs.config.retry_delay,
                cancel,
            };
            fetch.run(file, done).await?;
        }
        if !have {
            self.changed.store(true, Relaxed);
        }
        done.store(file.size, Relaxed);
        self.record(file).await
    }

    /// Is the right version of this file on disk? Trusts the checksum noted when Hoard saved it,
    /// and reads the file if there's none (older versions, copied in by hand, or found damaged).
    async fn already_have(&self, file: &RepoFile, cancel: &CancellationToken) -> Result<bool, Stop> {
        let path = self.dir.join(&file.path);
        let known = self.meta.lock().unwrap().0.files.get(&file.path) == Some(&FileRecord::from(file));
        let (owned, token) = (file.clone(), cancel.clone());
        let have = tokio::task::spawn_blocking(move || {
            if known && fs::metadata(&path).is_ok_and(|m| m.is_file() && m.len() == owned.size) {
                return true;
            }
            // Unreadable counts as damaged: a fresh copy replaces it.
            matches!(download::find_problem(&path, &owned, &token, |_| {}), Ok(None))
        });
        let have = have.await.map_err(|e| Stop::failed(format!("Internal error: {e}")))?;
        if cancel.is_cancelled() { Err(Stop::Cancelled) } else { Ok(have) }
    }

    /// Take the file from an old version, if one has it and it's still intact.
    async fn reuse(&self, file: &RepoFile, cancel: &CancellationToken) -> Result<bool, Stop> {
        let Some(kept) = self.kept_files.get(&FileRecord::from(file)) else { return Ok(false) };
        if self.job.again.contains(&file.path) {
            return Ok(false); // old versions share the damaged file
        }
        let (dir, kept, file, token) = (self.dir.clone(), kept.clone(), file.clone(), cancel.clone());
        let reused = tokio::task::spawn_blocking(move || {
            matches!(download::find_problem(&kept, &file, &token, |_| {}), Ok(None))
                && versions::put_in_place(&dir, &kept, &file.path).is_ok()
        });
        let reused = reused.await.map_err(|e| Stop::failed(format!("Internal error: {e}")))?;
        if cancel.is_cancelled() && !reused { Err(Stop::Cancelled) } else { Ok(reused) }
    }

    async fn record(&self, file: &RepoFile) -> Result<(), Stop> {
        let snapshot = {
            let mut guard = self.meta.lock().unwrap();
            let (meta, saved_at) = &mut *guard;
            meta.files.insert(file.path.clone(), FileRecord::from(file));
            if saved_at.elapsed() < SAVE_EVERY {
                return Ok(());
            }
            *saved_at = Instant::now();
            meta.clone()
        };
        let dir = self.dir.clone();
        blocking(move || storage::write_meta(&dir, &snapshot).map_err(|e| Error::io("write to", &dir, e)))
            .await
            .map_err(|e| Stop::failed(e.message))?;
        self.jobs.shelf.forget(&self.job.name);
        Ok(())
    }

    /// Record how it ended.
    fn wrap_up(self, result: Result<(), Stop>) -> Result<(), Stop> {
        let (mut meta, _) = self.meta.into_inner().unwrap();
        let dir = &self.dir;
        let ended = !self.jobs.closing.is_cancelled(); // at shutdown it's only interrupted
        let untouched = ended && !self.changed.load(Relaxed);

        let choice = meta.keep;
        if result.is_ok() {
            meta.keep = None;
            meta.incomplete = false;
            meta.mixed = false;
            meta.downloaded_at = Some(now());
            let files = records(&self.job.files);
            // Files that left the repo go, if an old version holds them or someone chose to replace
            // the old version. Otherwise they stay, but are no longer checked.
            versions::remove_dropped(dir, &meta.files, &files, choice == Some(false));
            versions::share_repaired(dir, &self.job.again, &files);
            meta.files = files;
        } else if untouched
            && self.created_dir
            && storage::partial_bytes(dir) == 0
            && storage::list_files(dir).is_empty()
        {
            // Nothing was saved (a gated model, say), so don't leave an empty model on the shelf.
            let _ = fs::remove_dir_all(dir);
            return result;
        } else if untouched && let Some(previous) = self.previous.filter(|m| !m.incomplete || self.kept.is_some()) {
            // The model is still exactly what it was before.
            meta = previous;
            if let Some(kept) = &self.kept {
                let _ = versions::delete_dir(dir, kept);
            }
        }

        let saved = storage::write_meta(dir, &meta);
        if result.is_ok() {
            saved.map_err(|e| Stop::failed(format!("Downloaded, but can't write to {}: {e}", dir.display())))?;
            storage::clean_parts(dir);
            versions::drop_duplicate(dir, &meta);
            if let Some(limit) = self.jobs.config.keep_versions {
                // A version someone chose to keep outlasts the update, even with KEEP_VERSIONS=0.
                versions::prune(dir, if choice.is_some() { limit.max(1) } else { limit });
            }
        } else if let Err(err) = saved {
            tracing::warn!("can't write to {}: {err}", dir.display());
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn space_counts_the_reserve_and_other_downloads() {
        assert!(check_space(60, 0, 100, 40).is_ok());
        assert!(check_space(61, 0, 100, 40).is_err());
        assert!(check_space(50, 10, 100, 40).is_ok());
        let refused = check_space(50, 11, 100, 40).unwrap_err();
        assert!(refused.message.contains("plus 11 B for other downloads"), "{}", refused.message);
        assert!(check_space(0, 0, 10, 40).is_ok(), "nothing to fetch, nothing to refuse");
    }
}
