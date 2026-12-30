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
//! At most MAX_PARALLEL_DOWNLOADS run at once; the rest wait in order. Downloads other programs are
//! waiting for (see demand.rs) don't stand in line, and take on more files while they run. The list is saved to
//! CONFIG_DIR/jobs.json, and unfinished downloads continue by themselves after a restart.
//! While a download is unfinished, the model's `.hoard.json` says `"incomplete": true`.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    task::Poll,
    time::{Duration, Instant},
};

use axum::http::StatusCode;
use chrono::{DateTime, SecondsFormat, Utc};
use futures_util::stream::{FuturesUnordered, StreamExt};
use serde::{Deserialize, Serialize};
use tokio::sync::{AcquireError, Notify, OwnedSemaphorePermit, Semaphore, watch};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

use crate::{
    claims::{Claim, Claims, Use},
    config::Config,
    download::{self, Fetch, Limiter, Progress, Stop},
    error::{Error, Result, blocking},
    hub::{Hub, ModelInfo, RepoFile},
    notify::Notifier,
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
/// A program asks for a model's files one after another, so a download made for one stays open this
/// long for the next file. In units of `Config::retry_delay` (seconds).
const LINGER: u32 = 5;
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
    pub fn is_active(self) -> bool {
        matches!(self, Self::Queued | Self::Downloading | Self::Retrying)
    }
}

#[derive(Clone, Debug)]
pub struct State {
    pub status: Status,
    attempt: u32,
    pub error: Option<String>,
    retry_at: Option<String>,
    finished_at: Option<String>,
}

pub struct Job {
    id: String,
    name: String,
    /// What becomes `.hoard.json`, as planned when the job was made.
    meta: Meta,
    sha: String,
    items: Mutex<Items>,
    /// There are new items, or more urgent ones.
    grown: Notify,
    /// Files to fetch anew even if they look right (Repair).
    again: Vec<String>,
    /// Another program asked for it.
    demand: bool,
    /// It takes the place of an earlier version.
    is_update: bool,
    started_at: String,
    state: watch::Sender<State>,
    cancel: CancellationToken,
}

/// The files of a job.
#[derive(Default)]
struct Items {
    list: Vec<Item>,
    /// The selection they came from.
    include: Option<Vec<String>>,
    /// Someone is waiting for these, by index.
    urgent: HashSet<usize>,
    /// Too late to add more.
    closed: bool,
    // Kept apart from the list, which a finished job no longer has after a restart.
    file_count: usize,
    total_bytes: u64,
    needed_bytes: u64,
    done_before: u64,
}

#[derive(Clone)]
struct Item {
    file: RepoFile,
    progress: Arc<Progress>,
}

impl Items {
    fn done_bytes(&self) -> u64 {
        self.done_before + self.list.iter().map(|item| item.progress.bytes.load(Relaxed)).sum::<u64>()
    }

    /// What to fetch next. If there's no room, only something urgent.
    fn next(&self, started: &HashSet<usize>, room: bool) -> Option<usize> {
        let urgent = self.urgent.iter().copied().filter(|i| !started.contains(i)).min();
        urgent.or_else(|| (0..self.list.len()).filter(|_| room).find(|i| !started.contains(i)))
    }
}

/// A file that's on its way, for whoever wants to read it meanwhile.
pub struct Coming {
    pub file: RepoFile,
    pub progress: Arc<Progress>,
    pub state: watch::Receiver<State>,
    /// Where its data goes first, and where it ends up.
    pub part: PathBuf,
    pub target: PathBuf,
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
    /// Another program asked for it.
    #[serde(default)]
    demand: bool,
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

    /// Bytes this job may still write.
    fn remaining(&self) -> u64 {
        let items = self.items.lock().unwrap();
        items.total_bytes.saturating_sub(items.done_bytes())
    }

    fn files(&self) -> Vec<RepoFile> {
        self.items.lock().unwrap().list.iter().map(|item| item.file.clone()).collect()
    }

    fn include(&self) -> Option<Vec<String>> {
        self.items.lock().unwrap().include.clone()
    }

    fn view(&self) -> JobView {
        let state = self.state.borrow().clone();
        let items = self.items.lock().unwrap();
        JobView {
            id: self.id.clone(),
            repo_id: self.meta.repo_id.clone(),
            name: self.name.clone(),
            revision: self.meta.revision.clone(),
            sha: self.sha.clone(),
            include: items.include.clone(),
            file_count: items.file_count,
            total_bytes: items.total_bytes,
            needed_bytes: items.needed_bytes,
            done_bytes: items.done_bytes(),
            status: state.status,
            attempt: state.attempt,
            error: state.error,
            retry_at: state.retry_at,
            started_at: self.started_at.clone(),
            finished_at: state.finished_at,
            pinned: self.meta.pinned,
            demand: self.demand,
        }
    }

    fn saved(&self) -> SavedJob {
        let unfinished = self.status().is_active().then(|| Unfinished {
            meta: Meta { include: self.include(), ..self.meta.clone() },
            files: self.files(),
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
    /// Another program asked for it.
    pub demand: bool,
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
    notifier: Arc<Notifier>,
    limiter: Limiter,
    /// Programs ask for several files at once. One by one, they end up in the same job.
    demands: tokio::sync::Mutex<()>,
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
        notifier: Arc<Notifier>,
        closing: CancellationToken,
    ) -> Self {
        Self {
            notifier,
            limiter: Limiter::new(config.max_speed),
            demands: Default::default(),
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
        self.start_with(info, request).await
    }

    async fn start_with(self: &Arc<Self>, info: ModelInfo, request: Request<'_>) -> Result<JobView> {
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
            let needed = job.items.lock().unwrap().needed_bytes;
            check_space(needed, pending, free, self.config.min_free_bytes)?;
            if job.demand {
                // One line per model, however often a program comes back for more.
                list.retain(|j| !j.demand || j.name != job.name);
            }
            list.push(job.clone());
        }
        self.checks.forget(&job.name);
        self.launch(job.clone(), claim).await;
        self.save();
        Ok(job.view())
    }

    /// Another program needs a file that isn't on the shelf: fetch it, along with whatever else is
    /// being downloaded of this model.
    pub async fn demand(
        self: &Arc<Self>,
        info: &ModelInfo,
        branch: &str,
        pinned: bool,
        file: &RepoFile,
    ) -> Result<Coming> {
        let _one_by_one = self.demands.lock().await;
        let (shelf, id) = (self.shelf.clone(), info.id.clone());
        let name = blocking(move || Ok(shelf.folder_of(&id))).await?;
        let busy = || Error::conflict(format!("{} is being changed on this Hoard. Try again later.", info.id));
        let mut started = false;
        // Start, then join. The first round may find a job that's just ending.
        for _ in 0..4 {
            let last = self.list.lock().unwrap().iter().rev().find(|j| j.name == name).cloned();
            match last {
                Some(job) if job.status().is_active() => {
                    if job.sha != info.sha {
                        return Err(busy());
                    }
                    if let Some(progress) = self.grow(&job, file).await? {
                        let dir = self.config.models_dir.join(&name);
                        return Ok(Coming {
                            part: download::part_path(&dir, &job.sha, file),
                            target: dir.join(&file.path),
                            file: file.clone(),
                            progress,
                            state: job.state.subscribe(),
                        });
                    }
                    let mut state = job.state.subscribe();
                    let _ = tokio::time::timeout(STOP_WAIT, state.wait_for(|s| !s.status.is_active())).await;
                }
                // Programs try again by themselves, which would make Stop useless.
                Some(job) if job.status() == Status::Cancelled && job.sha == info.sha => {
                    return Err(Error::new(
                        StatusCode::FORBIDDEN,
                        format!("Someone stopped the download of {} on this Hoard. Resume it there first.", info.id),
                    ));
                }
                Some(job) if started => {
                    let error = job.state.borrow().error.clone();
                    return Err(error.map_or_else(busy, Error::internal));
                }
                _ => {
                    let request = Request {
                        repo_id: &info.id,
                        revision: branch,
                        include: Some(vec![file.path.clone()]),
                        commit: Some(&info.sha),
                        pinned,
                        demand: true,
                        ..Request::default()
                    };
                    self.start_with(info.clone(), request).await?;
                    started = true;
                }
            }
        }
        Err(busy())
    }

    /// Make sure a running job gets this file, and soon. None if the job is about to end.
    async fn grow(self: &Arc<Self>, job: &Arc<Job>, file: &RepoFile) -> Result<Option<Arc<Progress>>> {
        let shelf = self.shelf.clone();
        let free = blocking(move || shelf.disk()).await?.free;
        let progress = {
            let list = self.list.lock().unwrap();
            let pending = list.iter().filter(|j| j.status().is_active()).map(|j| j.remaining()).sum();
            let mut items = job.items.lock().unwrap();
            if items.closed {
                return Ok(None);
            }
            let index = match items.list.iter().position(|item| item.file.path == file.path) {
                Some(index) => index,
                None => {
                    check_space(file.size, pending, free, self.config.min_free_bytes)?;
                    items.list.push(Item { file: file.clone(), progress: Arc::default() });
                    items.include = selection::merge(items.include.as_deref(), Some(std::slice::from_ref(&file.path)));
                    items.file_count += 1;
                    items.total_bytes += file.size;
                    items.needed_bytes += file.size;
                    items.list.len() - 1
                }
            };
            items.urgent.insert(index);
            items.list[index].progress.clone()
        };
        job.grown.notify_one();
        self.save();
        Ok(Some(progress))
    }

    /// Did the last download of this model end in an error, rather than because someone stopped it?
    pub fn has_failed(&self, name: &str) -> bool {
        let list = self.list.lock().unwrap();
        list.iter().rev().find(|j| j.name == name).is_some_and(|j| j.status() == Status::Error)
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
        let turn = if job.demand { Turn::Free } else { Turn::take(self.slots.clone()).await };
        if !matches!(turn, Turn::Later(_)) {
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
            job.items.lock().unwrap().closed = true;
            jobs.shelf.forget(&job.name);
            drop(claim); // before the new status, so whoever sees it can act on the folder
            if jobs.closing.is_cancelled() && status != Status::Done {
                return;
            }
            tracing::info!("{}: {status:?} {}", job.meta.repo_id, error.as_deref().unwrap_or(""));
            jobs.tell(&job, status, error.as_deref());
            job.set(|s| {
                *s = State { status, attempt: s.attempt, error, retry_at: None, finished_at: Some(now()) };
            });
            jobs.save();
        });
    }

    /// Notify whoever asked to be. Someone who presses Stop knows, and so does a waiting program.
    fn tell(&self, job: &Job, status: Status, error: Option<&str>) {
        let repo = &job.meta.repo_id;
        let size = human(job.items.lock().unwrap().total_bytes);
        let (event, message) = match status {
            _ if job.demand => return,
            Status::Done if job.is_update => {
                ("updated", format!("Updated {repo} to version {} ({size})", job.sha.get(..7).unwrap_or(&job.sha)))
            }
            Status::Done => ("downloaded", format!("Downloaded {repo} ({size})")),
            Status::Error => ("failed", format!("The download of {repo} failed: {}", error.unwrap_or("unknown error"))),
            _ => return,
        };
        self.notifier.send(event, message, std::slice::from_ref(repo));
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
        tracing::info!("{}: downloading {} files at {}", job.meta.repo_id, job.files().len(), job.sha);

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
        let job = Job::restored(view, Some(unfinished), State { status: Status::Queued, error: None, ..state });
        let (files, include) = (job.files(), job.meta.include.clone());
        *job.items.lock().unwrap() = Items::plan(&dir, &job.sha, files, include, &job.again);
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
        let items = Items {
            list: files.into_iter().map(|file| Item { file, progress: Arc::default() }).collect(),
            include: meta.include.clone(),
            file_count: view.file_count,
            total_bytes: view.total_bytes,
            needed_bytes: view.needed_bytes,
            done_before: view.done_bytes,
            ..Items::default()
        };
        Self {
            id: view.id,
            name: view.name,
            meta,
            sha: view.sha,
            items: Mutex::new(items),
            grown: Notify::new(),
            again,
            demand: view.demand,
            is_update: false,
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
    /// It needs no slot.
    Free,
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

    async fn wait(self) -> Result<Option<OwnedSemaphorePermit>, AcquireError> {
        match self {
            Self::Free => Ok(None),
            Self::Now(permit) => permit.map(Some),
            Self::Later(turn) => turn.await.map(Some),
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
    demand: bool,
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
            demand: request.demand,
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
    // A program asking for a file must not change what's there already.
    if wish.demand && dir.exists() && previous.as_ref().is_none_or(|m| m.sha.as_ref() != Some(&info.sha)) {
        return Err(Error::conflict(format!("This Hoard has another version of {}", info.id)));
    }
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
    let items = Items::plan(dir, &info.sha, files, include.clone(), &again);

    let old = previous.unwrap_or_default();
    // A pin and a note belong to a version. It may be the current one, or come back from the old ones.
    let same = if old.sha.as_ref() == Some(&info.sha) {
        Some((old.pinned, old.note))
    } else {
        versions::list(dir).into_iter().find(|v| v.sha == info.sha).map(|v| (v.meta.pinned, v.meta.note))
    };
    let (pinned, note) = same.unwrap_or_default();
    let is_update = old.sha.as_ref().is_some_and(|sha| *sha != info.sha);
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
        auto_update: old.auto_update && !(pinned || wish.pinned),
        files: old.files,
        extra: old.extra,
    };
    Ok(Job {
        id: uuid::Uuid::new_v4().simple().to_string()[..8].to_owned(),
        name,
        meta,
        sha: info.sha,
        items: Mutex::new(items),
        grown: Notify::new(),
        again,
        demand: wish.demand,
        is_update,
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
            download_bytes: job.items.lock().unwrap().needed_bytes,
        };
        if !changes.known {
            return changes;
        }
        let new = records(&job.files());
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

impl Items {
    fn plan(dir: &Path, sha: &str, files: Vec<RepoFile>, include: Option<Vec<String>>, again: &[String]) -> Self {
        let have = present(dir, sha, &files, again);
        let total_bytes = files.iter().map(|f| f.size).sum();
        Self {
            include,
            file_count: files.len(),
            total_bytes,
            needed_bytes: total_bytes - have.iter().sum::<u64>(),
            list: files
                .into_iter()
                .zip(have)
                .map(|(file, bytes)| Item { file, progress: Arc::new(Progress::at(bytes)) })
                .collect(),
            ..Self::default()
        }
    }
}

/// Bytes already on disk, per file.
fn present(dir: &Path, sha: &str, files: &[RepoFile], again: &[String]) -> Vec<u64> {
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
    files.iter().map(bytes).collect()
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
        // A file some program wants on top doesn't make a finished model unfinished, so the files
        // that are here stay available, whatever happens to the new one.
        let finished = |old: &Meta| !old.incomplete && !old.files.is_empty() && old.sha == meta.sha;
        meta.incomplete = !(job.demand && previous.as_ref().is_some_and(finished));
        match &previous {
            // Continuing after a restart: the folder knows best which files are finished.
            Some(on_disk) if (on_disk.incomplete || job.demand) && on_disk.sha == meta.sha => {
                meta.files = on_disk.files.clone();
            }
            _ => meta.files.retain(|path, _| !job.again.contains(path)),
        }
        let mut kept = None;
        if let Some(old) = previous.as_ref().filter(|old| old.sha != meta.sha) {
            let wanted = old.pinned || meta.keep.unwrap_or(jobs.config.keep_versions != Some(0));
            // Nobody misses a version whose files are all in the new one, unless they marked it.
            let missed = old.pinned || old.note.is_some() || versions::loses_files(&old.files, &records(&job.files()));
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
        let mut work = FuturesUnordered::new();
        let mut started = HashSet::new();
        let mut disk_check = tokio::time::interval(DISK_CHECK_EVERY);
        let linger = if self.job.demand { self.jobs.config.retry_delay * LINGER } else { Duration::ZERO };
        let mut idle_since = None;
        let stop = loop {
            while let Some(index) = self.job.items.lock().unwrap().next(&started, work.len() < FILE_WORKERS) {
                started.insert(index);
                work.push(self.fetch_one(index, &cancel));
            }
            // Kept from round to round: the disk check mustn't start the wait over.
            idle_since = work.is_empty().then(|| idle_since.unwrap_or_else(Instant::now));
            let close_at = idle_since.unwrap_or_else(Instant::now) + linger;
            tokio::select! {
                Some(result) = work.next() => if let Err(stop) = result { break stop },
                () = self.job.grown.notified() => {}
                () = tokio::time::sleep_until(close_at.into()), if work.is_empty() => {
                    let mut items = self.job.items.lock().unwrap();
                    if items.list.len() == started.len() {
                        items.closed = true;
                        return Ok(());
                    }
                }
                () = cancel.cancelled() => break Stop::Cancelled,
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
        let Item { file, progress } = &self.job.items.lock().unwrap().list[index].clone();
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
                limiter: &self.jobs.limiter,
                cancel,
            };
            fetch.run(file, progress).await?;
        }
        if !have {
            self.changed.store(true, Relaxed);
        }
        progress.finished(file.size);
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
            meta.include = self.job.include();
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
        meta.include = self.job.include();
        let dir = &self.dir;
        let ended = !self.jobs.closing.is_cancelled(); // at shutdown it's only interrupted
        let untouched = ended && !self.changed.load(Relaxed);

        let choice = meta.keep;
        if result.is_ok() {
            meta.keep = None;
            meta.incomplete = false;
            meta.mixed = false;
            meta.downloaded_at = Some(now());
            let files = records(&self.job.files());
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
        } else if untouched
            && let Some(previous) = self.previous.clone().filter(|m| !m.incomplete || self.kept.is_some())
        {
            // The model is still exactly what it was before.
            meta = previous;
            if let Some(kept) = &self.kept {
                let _ = versions::delete_dir(dir, kept);
            }
        } else if ended
            && self.job.demand
            && !meta.files.is_empty()
            && self.previous.as_ref().is_none_or(|previous| !previous.incomplete && !previous.files.is_empty())
        {
            // The files that made it are fine by themselves, so don't call the model unfinished
            // because of one some program wanted as well.
            let missing = |path: &String| !meta.files.contains_key(path);
            let failed: Vec<_> = self.job.files().into_iter().map(|f| f.path).filter(missing).collect();
            if let Some(include) = &mut meta.include {
                include.retain(|path| !failed.contains(path));
            }
            meta.incomplete = false;
            meta.downloaded_at = Some(now());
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
