//! Fetching one file: resume where it stopped, retry when the connection breaks,
//! and only put it in place once its checksum is right.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, Write},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
    time::Duration,
};

use reqwest::{Response, StatusCode, header};
use sha1::{Digest, Sha1};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::{
    checksum::{Checksum, Hasher, hex},
    hub::{self, Hub, RepoFile},
    storage,
};

/// Attempts in a row that get no new data before giving up. The job then waits longer (see jobs.rs).
const MAX_ATTEMPTS: u32 = 4;
const MAX_RETRY_DELAY: Duration = Duration::from_secs(60);
const HASH_BLOCK: usize = 1 << 20;

#[derive(Debug, PartialEq)]
pub enum Stop {
    Cancelled,
    Failed {
        message: String,
        /// Could trying again later help? (The network, say, but not a full disk.)
        retry: bool,
    },
}

impl Stop {
    pub fn failed(message: impl Into<String>) -> Self {
        Self::Failed { message: message.into(), retry: false }
    }

    pub fn later(message: impl Into<String>) -> Self {
        Self::Failed { message: message.into(), retry: true }
    }
}

/// How one attempt went wrong.
enum Trouble {
    /// Worth another try, after the given time if the server asked for one.
    Retry(String, Option<Duration>),
    /// What we have so far is useless; begin again.
    StartOver(String),
    Stop(Stop),
}

fn fatal(message: impl Into<String>) -> Trouble {
    Trouble::Stop(Stop::failed(message))
}

pub struct Fetch<'a> {
    pub hub: &'a Hub,
    pub repo_id: &'a str,
    pub sha: &'a str,
    pub model_dir: &'a Path,
    pub retry_delay: Duration,
    pub cancel: &'a CancellationToken,
}

/// Where the unfinished data of a file lives. Named after the content, so a newer revision of the
/// file starts fresh, and after the path, so two identical files don't share one.
pub fn part_path(model_dir: &Path, sha: &str, file: &RepoFile) -> PathBuf {
    let path = hex(&Sha1::digest(&file.path));
    let content = file.checksum.as_ref().map_or(sha, Checksum::hex);
    storage::parts_dir(model_dir).join(format!("{}.{content}.part", &path[..16]))
}

/// The file's bytes already on disk, judging by size alone. With `replace`, a file that's in place
/// doesn't count, only what was fetched to replace it.
pub fn bytes_present(model_dir: &Path, sha: &str, file: &RepoFile, replace: bool) -> u64 {
    match fs::metadata(model_dir.join(&file.path)) {
        Ok(meta) if !replace && meta.is_file() && meta.len() == file.size => file.size,
        _ => fs::metadata(part_path(model_dir, sha, file)).map_or(0, |m| m.len().min(file.size)),
    }
}

impl Fetch<'_> {
    /// Download `file` into place. `done` follows how much of it is on disk.
    pub async fn run(&self, file: &RepoFile, done: &Arc<AtomicU64>) -> Result<(), Stop> {
        let path = part_path(self.model_dir, self.sha, file);
        let mut part = self.open_part(path, file, done).await?;
        let mut failures = 0;
        let mut started_over = false;

        loop {
            let before = part.len;
            let (returned, result) = self.attempt(part, file).await;
            // The part is only lost if its writer failed, and then `result` is a Stop.
            let trouble = match (returned, result) {
                (Some(finished), Ok(())) => match self.finish(finished, file).await? {
                    None => return Ok(()),
                    Some(rejected) => {
                        part = rejected;
                        Trouble::StartOver(format!("{}: the downloaded data is damaged (wrong checksum)", file.path))
                    }
                },
                (Some(returned), Err(trouble)) => {
                    part = returned;
                    trouble
                }
                (None, Err(Trouble::Stop(stop))) => return Err(stop),
                (None, _) => return Err(Stop::failed("Internal error while writing")),
            };

            if part.len > before {
                failures = 0;
            }
            failures += 1;
            let (message, wait) = match trouble {
                Trouble::Stop(stop) => return Err(stop),
                Trouble::Retry(message, wait) => (message, wait),
                Trouble::StartOver(message) => {
                    part.clear().map_err(|e| write_failed(file, &e))?;
                    if started_over {
                        return Err(Stop::failed(message));
                    }
                    started_over = true;
                    (message, None)
                }
            };
            if failures >= MAX_ATTEMPTS {
                return Err(Stop::later(message));
            }
            let backoff = self.retry_delay * 2u32.pow(failures - 1);
            let wait = wait.unwrap_or(backoff).min(MAX_RETRY_DELAY);
            tracing::warn!("{} {}: {message}; trying again in {wait:?}", self.repo_id, file.path);
            tokio::select! {
                () = tokio::time::sleep(wait) => {}
                () = self.cancel.cancelled() => return Err(Stop::Cancelled),
            }
        }
    }

    async fn open_part(&self, path: PathBuf, file: &RepoFile, done: &Arc<AtomicU64>) -> Result<Part, Stop> {
        let (owned, done, cancel) = (file.clone(), done.clone(), self.cancel.clone());
        tokio::task::spawn_blocking(move || Part::open(&path, &owned, done, &cancel))
            .await
            .map_err(|e| Stop::failed(format!("Internal error: {e}")))?
            .map_err(|e| if self.cancel.is_cancelled() { Stop::Cancelled } else { write_failed(file, &e) })
    }

    /// One request. Always hands the part back, unless writing to it failed.
    async fn attempt(&self, part: Part, file: &RepoFile) -> (Option<Part>, Result<(), Trouble>) {
        if part.len == file.size {
            return (Some(part), Ok(()));
        }
        let mut response = match self.request(file, part.len).await {
            Ok(response) => response,
            Err(trouble) => return (Some(part), Err(trouble)),
        };

        // Disks can be slow, so writing and hashing happen on their own thread.
        // The short queue makes the network wait for the disk instead of filling memory.
        let mut remaining = file.size - part.len;
        let (chunks, queue) = mpsc::channel(32);
        let writer = tokio::task::spawn_blocking(move || part.write_all(queue));

        let result = loop {
            let chunk = tokio::select! {
                chunk = response.chunk() => chunk,
                () = self.cancel.cancelled() => break Err(Trouble::Stop(Stop::Cancelled)),
            };
            match chunk {
                Ok(Some(chunk)) if chunk.len() as u64 > remaining => {
                    break Err(Trouble::StartOver(format!("{}: the server sent more data than expected", file.path)));
                }
                Ok(Some(chunk)) => {
                    remaining -= chunk.len() as u64;
                    if chunks.send(chunk).await.is_err() {
                        break Ok(()); // the writer failed; its error is collected below
                    }
                }
                Ok(None) if remaining == 0 => break Ok(()),
                Ok(None) => break Err(Trouble::Retry(format!("{}: the connection closed early", file.path), None)),
                Err(err) => {
                    tracing::debug!("{err:?}");
                    break Err(Trouble::Retry(format!("{}: the connection broke", file.path), None));
                }
            }
        };
        drop(chunks);
        match writer.await {
            Ok(Ok(part)) => (Some(part), result),
            Ok(Err(err)) => (None, Err(Trouble::Stop(write_failed(file, &err)))),
            Err(err) => (None, Err(fatal(format!("Internal error: {err}")))),
        }
    }

    async fn request(&self, file: &RepoFile, offset: u64) -> Result<Response, Trouble> {
        let response = tokio::select! {
            response = self.hub.open_file(self.repo_id, self.sha, &file.path, offset) => response,
            () = self.cancel.cancelled() => return Err(Trouble::Stop(Stop::Cancelled)),
        };
        let response = response.map_err(|err| {
            tracing::debug!("{err:?}");
            Trouble::Retry(format!("{}: can't reach Hugging Face", file.path), None)
        })?;

        match response.status() {
            StatusCode::PARTIAL_CONTENT if range_start(&response) == Some(offset) => Ok(response),
            StatusCode::OK if offset == 0 => Ok(response),
            // The server ignored the range, or sent another one than we asked for.
            StatusCode::OK | StatusCode::PARTIAL_CONTENT | StatusCode::RANGE_NOT_SATISFIABLE => {
                Err(Trouble::StartOver(format!("{}: the server can't resume this file", file.path)))
            }
            status => {
                let message = format!("{}: {}", file.path, hub::response_error(&response).message);
                // Links to the CDN expire. Asking Hugging Face again gives a fresh one.
                let temporary = status.is_server_error()
                    || status == StatusCode::TOO_MANY_REQUESTS
                    || status == StatusCode::REQUEST_TIMEOUT
                    || !self.hub.is_own(&response);
                Err(if temporary { Trouble::Retry(message, retry_after(&response)) } else { fatal(message) })
            }
        }
    }

    /// Verify a complete part and move it into place. Returns the part if its checksum is wrong.
    async fn finish(&self, part: Part, file: &RepoFile) -> Result<Option<Part>, Stop> {
        let (target, owned) = (self.model_dir.join(&file.path), file.clone());
        tokio::task::spawn_blocking(move || part.finish(&target, &owned))
            .await
            .map_err(|e| Stop::failed(format!("Internal error: {e}")))?
            .map_err(|e| write_failed(file, &e))
    }
}

fn write_failed(file: &RepoFile, err: &io::Error) -> Stop {
    if matches!(err.kind(), io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded) {
        return Stop::failed("The disk is full");
    }
    Stop::failed(format!("Can't save {}: {err}", file.path))
}

fn range_start(response: &Response) -> Option<u64> {
    let range = response.headers().get(header::CONTENT_RANGE)?.to_str().ok()?;
    range.strip_prefix("bytes ")?.split('-').next()?.parse().ok()
}

fn retry_after(response: &Response) -> Option<Duration> {
    let seconds = response.headers().get(header::RETRY_AFTER)?.to_str().ok()?.parse().ok()?;
    Some(Duration::from_secs(seconds))
}

/// An unfinished file, with the checksum of what it holds so far.
struct Part {
    path: PathBuf,
    file: File,
    len: u64,
    size: u64,
    checksum: Option<Checksum>,
    hasher: Hasher,
    done: Arc<AtomicU64>,
}

impl Part {
    fn open(path: &Path, file: &RepoFile, done: Arc<AtomicU64>, cancel: &CancellationToken) -> io::Result<Self> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let handle = OpenOptions::new().read(true).append(true).create(true).open(path)?;
        let mut part = Self {
            path: path.to_owned(),
            len: handle.metadata()?.len(),
            file: handle,
            size: file.size,
            checksum: file.checksum.clone(),
            hasher: Hasher::new(file.checksum.as_ref(), file.size),
            done,
        };
        if part.len > part.size {
            part.clear()?;
        }
        hash_file(&mut part.file, &mut part.hasher, cancel, |_| {})?;
        part.done.store(part.len, Relaxed);
        Ok(part)
    }

    fn clear(&mut self) -> io::Result<()> {
        self.file.set_len(0)?;
        self.file.rewind()?;
        self.len = 0;
        self.hasher = Hasher::new(self.checksum.as_ref(), self.size);
        self.done.store(0, Relaxed);
        Ok(())
    }

    fn write_all(mut self, mut queue: mpsc::Receiver<impl AsRef<[u8]>>) -> io::Result<Self> {
        while let Some(chunk) = queue.blocking_recv() {
            let chunk = chunk.as_ref();
            self.file.write_all(chunk)?;
            self.hasher.update(chunk);
            self.len += chunk.len() as u64;
            self.done.store(self.len, Relaxed);
        }
        Ok(self)
    }

    fn finish(mut self, target: &Path, file: &RepoFile) -> io::Result<Option<Self>> {
        let hasher = std::mem::replace(&mut self.hasher, Hasher::None);
        if !hasher.matches(file.checksum.as_ref()) {
            return Ok(Some(self));
        }
        self.file.sync_all()?;
        if let Some(dir) = target.parent() {
            fs::create_dir_all(dir)?;
        }
        fs::rename(&self.path, target)?;
        Ok(None)
    }
}

/// Compare a file on disk with what the repo says. Returns what's wrong with it, if anything.
/// `progress` is told how many bytes were read.
pub fn find_problem(
    path: &Path,
    file: &RepoFile,
    cancel: &CancellationToken,
    progress: impl FnMut(u64),
) -> io::Result<Option<&'static str>> {
    let mut handle = match File::open(path) {
        Err(e) if matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory) => {
            return Ok(Some("missing"));
        }
        other => other?,
    };
    let meta = handle.metadata()?;
    if !meta.is_file() {
        return Ok(Some("missing"));
    }
    if meta.len() != file.size {
        return Ok(Some("wrong size"));
    }
    let mut hasher = Hasher::new(file.checksum.as_ref(), file.size);
    hash_file(&mut handle, &mut hasher, cancel, progress)?;
    Ok((!hasher.matches(file.checksum.as_ref())).then_some("changed or corrupted"))
}

fn hash_file(
    file: &mut File,
    hasher: &mut Hasher,
    cancel: &CancellationToken,
    mut progress: impl FnMut(u64),
) -> io::Result<()> {
    if matches!(hasher, Hasher::None) {
        return Ok(());
    }
    let mut block = vec![0; HASH_BLOCK];
    loop {
        if cancel.is_cancelled() {
            return Err(io::Error::other("cancelled"));
        }
        match file.read(&mut block)? {
            0 => return Ok(()),
            n => {
                hasher.update(&block[..n]);
                progress(n as u64);
            }
        }
    }
}
