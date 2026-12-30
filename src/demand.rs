//! Models that aren't on the shelf yet, for programs that ask for them (FETCH_MISSING).
//!
//! What a repo holds comes from Hugging Face. When a program wants one of its files, a download is
//! started or joined (see jobs.rs), and the program gets the data while it's being saved: programs
//! give up if nothing arrives for about ten seconds, so they can't wait for the whole file.

use std::{
    collections::HashMap,
    io::{self, SeekFrom},
    sync::{Arc, Mutex, atomic::Ordering::Relaxed},
    time::{Duration, Instant},
};

use axum::body::{Body, Bytes};
use futures_util::stream;
use tokio::{
    fs::File,
    io::{AsyncReadExt, AsyncSeekExt},
};

use crate::{
    App,
    error::{Error, Result, blocking},
    hub::ModelInfo,
    jobs::Coming,
    mirror, versions,
};

/// Programs ask about the same repo many times in a row.
const REMEMBER: Duration = Duration::from_secs(300);
const REMEMBER_AT_MOST: usize = 200;
/// When Hugging Face can't be reached, don't make every request find that out for itself.
/// In units of `Config::retry_delay` (seconds).
const OFFLINE_FOR: u32 = 30;
/// Programs hang up after about ten seconds without an answer. Until then an error can still be
/// reported properly, rather than by breaking off.
const FIRST_BYTE: Duration = Duration::from_secs(8);
const LOOK_AGAIN: Duration = Duration::from_millis(50);
const READ_BLOCK: u64 = 256 << 10;

/// One version of a repo on Hugging Face.
pub struct Listing {
    pub info: ModelInfo,
    /// The branch to follow once it's on the shelf.
    pub branch: String,
    /// The program asked for a commit the branch has moved on from.
    pub pinned: bool,
}

/// The repo in lower case, and what was asked for.
type RepoRevision = (String, String);

#[derive(Default)]
pub struct Catalog {
    known: Mutex<HashMap<RepoRevision, (Instant, Arc<Listing>)>>,
    offline: Mutex<Option<(Instant, Error)>>,
}

/// The version of a repo that a program means, if it's one Hoard may fetch files of. That's any
/// version of a new model, but only the current one of a model on the shelf: a program asking for
/// a file must never replace what's there.
pub async fn listing(app: &App, repo: &str, revision: &str) -> Result<Option<Arc<Listing>>> {
    let (shelf, wanted) = (app.shelf.clone(), repo.to_owned());
    let local = blocking(move || Ok(mirror::find(&shelf, &wanted).map(|(_, meta)| meta))).await?;
    let Some(local) = local else { return app.catalog.look_up(app, repo, revision).await.map(Some) };
    let Some(sha) = local.sha else { return Ok(None) }; // added by hand
    let branch = if local.revision.is_empty() { "main" } else { &local.revision };
    if revision != branch && !mirror::is_commit(&sha, revision) {
        return Ok(None);
    }
    app.catalog.at_commit(app, &local.repo_id, &sha, branch, false).await.map(Some)
}

impl Catalog {
    async fn look_up(&self, app: &App, repo: &str, revision: &str) -> Result<Arc<Listing>> {
        if let Some(listing) = self.remembered(repo, revision) {
            return Ok(listing);
        }
        if !versions::is_sha(revision) || revision.len() < 7 {
            return self.ask(app, repo, revision, revision, false).await;
        }
        // Programs ask what "main" is, and from then on for that commit. Follow the branch, then.
        match self.remembered(repo, "main") {
            Some(main) if mirror::is_commit(&main.info.sha, revision) => return Ok(main),
            _ => {}
        }
        let main = self.ask(app, repo, "main", "main", false).await;
        match main {
            Ok(main) if mirror::is_commit(&main.info.sha, revision) => Ok(main),
            _ => self.at_commit(app, repo, revision, "main", true).await,
        }
    }

    async fn at_commit(&self, app: &App, repo: &str, sha: &str, branch: &str, pinned: bool) -> Result<Arc<Listing>> {
        match self.remembered(repo, sha) {
            Some(listing) => Ok(listing),
            None => self.ask(app, repo, sha, branch, pinned).await,
        }
    }

    fn remembered(&self, repo: &str, revision: &str) -> Option<Arc<Listing>> {
        let known = self.known.lock().unwrap();
        let (at, listing) = known.get(&(repo.to_lowercase(), revision.to_owned()))?;
        (at.elapsed() < REMEMBER).then(|| listing.clone())
    }

    async fn ask(&self, app: &App, repo: &str, revision: &str, branch: &str, pinned: bool) -> Result<Arc<Listing>> {
        if let Some((until, err)) = &*self.offline.lock().unwrap()
            && Instant::now() < *until
        {
            return Err(err.clone());
        }
        let info = app.hub.model_info(repo, revision).await.inspect_err(|err| {
            if err.status.is_server_error() {
                let until = Instant::now() + app.config.retry_delay * OFFLINE_FOR;
                *self.offline.lock().unwrap() = Some((until, err.clone()));
            }
        })?;
        let listing = Arc::new(Listing { info, branch: branch.to_owned(), pinned });
        let mut known = self.known.lock().unwrap();
        known.retain(|_, (at, _)| at.elapsed() < REMEMBER);
        if known.len() >= REMEMBER_AT_MOST {
            known.clear();
        }
        for revision in [revision, &listing.info.sha] {
            known.insert((repo.to_lowercase(), revision.to_owned()), (Instant::now(), listing.clone()));
        }
        Ok(listing)
    }
}

// ---------- reading a file while it's being saved ----------

/// Follows a download, from one byte of the file to another.
pub struct Tail {
    coming: Coming,
    file: Option<File>,
    at: u64,
    end: u64,
    restarts: u32,
}

enum Next {
    Data(Bytes),
    NotYet,
    End,
}

impl Tail {
    pub fn new(coming: Coming, start: u64, length: u64) -> Self {
        let restarts = coming.progress.restarts.load(Relaxed);
        Self { coming, file: None, at: start, end: start + length, restarts }
    }

    /// Wait until there's something to send, or it's clear there won't be.
    pub async fn into_body(mut self) -> Result<Body> {
        let deadline = Instant::now() + FIRST_BYTE;
        let first = loop {
            match self.next().await {
                Ok(Next::Data(data)) => break data,
                Ok(Next::End) => return Ok(Body::empty()),
                Ok(Next::NotYet) if Instant::now() < deadline => {}
                Ok(Next::NotYet) => break Bytes::new(),
                Err(err) => return Err(Error::internal(err.to_string())),
            }
            tokio::time::sleep(LOOK_AGAIN).await;
        };
        let rest = stream::unfold(Some(self), |tail| async move {
            let mut tail = tail?;
            loop {
                match tail.next().await {
                    Ok(Next::Data(data)) => return Some((Ok(data), Some(tail))),
                    Ok(Next::End) => return None,
                    Ok(Next::NotYet) => tokio::time::sleep(LOOK_AGAIN).await,
                    // Breaks the connection, so the program knows it doesn't have everything.
                    Err(err) => return Some((Err(err), None)),
                }
            }
        });
        let first = stream::iter([Ok::<_, io::Error>(first)]);
        Ok(Body::from_stream(futures_util::StreamExt::chain(first, rest)))
    }

    async fn next(&mut self) -> io::Result<Next> {
        if self.at >= self.end {
            return Ok(Next::End);
        }
        // In this order, so the last words of a download that just ended aren't missed.
        let (active, error) = {
            let state = self.coming.state.borrow();
            (state.status.is_active(), state.error.clone())
        };
        let ready = self.coming.progress.is_ready();
        if !ready && self.coming.progress.restarts.load(Relaxed) != self.restarts {
            return Err(io::Error::other("The data was damaged on its way here and is fetched again"));
        }
        // Nobody gets a complete file before its checksum is found to be right.
        let size = self.coming.file.size;
        let available = if ready { size } else { size.saturating_sub(1) };
        let data = self.read(available.min(self.end), ready).await?;
        if !data.is_empty() {
            self.at += data.len() as u64;
            return Ok(Next::Data(data.into()));
        }
        if !active && !ready {
            return Err(io::Error::other(error.unwrap_or_else(|| "The download was stopped".into())));
        }
        Ok(Next::NotYet)
    }

    /// What there is up to `limit`, but not too much at once.
    async fn read(&mut self, limit: u64, ready: bool) -> io::Result<Vec<u8>> {
        let mut data = Vec::new();
        if self.at >= limit {
            return Ok(data);
        }
        if self.file.is_none() {
            // Finishing a download renames its file, so one that's open already stays the right one.
            let path = if ready { &self.coming.target } else { &self.coming.part };
            let mut file = match File::open(path).await {
                Err(err) if err.kind() == io::ErrorKind::NotFound && !ready => return Ok(data),
                other => other?,
            };
            file.seek(SeekFrom::Start(self.at)).await?;
            self.file = Some(file);
        }
        let file = self.file.as_mut().expect("just opened");
        file.take((limit - self.at).min(READ_BLOCK)).read_to_end(&mut data).await?;
        if data.is_empty() && ready {
            // The file was replaced after all: look again at what's in place now.
            if file.metadata().await?.len() != self.coming.file.size {
                self.file = None;
                let now = tokio::fs::metadata(&self.coming.target).await?.len();
                if now != self.coming.file.size {
                    return Err(io::Error::other("The file changed meanwhile"));
                }
            }
        }
        Ok(data)
    }
}

/// Web pages can make a browser send requests here, say with an <img>. That must not start
/// downloads. Every browser calls itself Mozilla, and pages can't change that for such requests.
pub fn may_fetch(app: &App, headers: &axum::http::HeaderMap) -> bool {
    let agent = headers.get(axum::http::header::USER_AGENT).map(|v| v.as_bytes()).unwrap_or_default();
    app.config.fetch_missing && !String::from_utf8_lossy(agent).to_ascii_lowercase().contains("mozilla")
}
