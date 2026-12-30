//! Hoard as a Hugging Face for other programs: with HF_ENDPOINT=http://nas:8080 they load models
//! from the shelf, without internet.
//!
//! This answers the requests huggingface_hub, transformers and llama.cpp make to find and
//! download a model, the way Hugging Face does:
//!
//! ```text
//! /api/models/<repo>                         about the model, and its files
//! /api/models/<repo>/revision/<revision>     the same for a branch or commit
//! /api/models/<repo>/refs                    branches
//! /api/models/<repo>/tree/<revision>/<path>  files with sizes and checksums
//! /<repo>/resolve/<revision>/<path>          one file
//! ```
//!
//! Only finished models are offered. While one is being updated, that's the version before.
//! With FETCH_MISSING, whatever isn't here is fetched from Hugging Face (see demand.rs).

use std::{
    borrow::Cow,
    collections::BTreeSet,
    fs,
    io::SeekFrom,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::Arc,
};

use axum::{
    Json,
    body::Body,
    extract::{Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use percent_encoding::percent_decode_str;
use serde_json::{Value, json};
use sha1::{Digest, Sha1};
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio_util::io::ReaderStream;

use crate::{
    App,
    checksum::{Checksum, hex},
    demand::{self, Listing, Tail},
    error::{Error, blocking},
    hub,
    storage::{self, Meta, Shelf},
    versions,
};

const READ_BLOCK: usize = 256 << 10;

pub async fn answer(State(app): State<Arc<App>>, request: Request) -> Response {
    let ask = match *request.method() {
        Method::GET | Method::HEAD => Ask::parse(request.uri().path()),
        _ => None,
    };
    let Some(ask) = ask else { return Error::not_found("Not found").into_response() };
    let query = request.uri().query().unwrap_or("");
    let recursive =
        query.split('&').any(|p| matches!(p.to_ascii_lowercase().as_str(), "recursive=true" | "recursive=1"));
    let (method, headers) = (request.method(), request.headers());

    let shelf = app.shelf.clone();
    let wanted = ask.clone();
    let on_shelf =
        blocking(move || Ok(versions_of(&shelf, &wanted.repo).and_then(|all| find_in(&all, &wanted, recursive))));
    let on_shelf = match on_shelf.await {
        Ok(result) => result,
        Err(err) => return err.into_response(),
    };
    // A file that's here is simply sent. A list may lack files that Hoard could fetch.
    let complete = matches!(on_shelf, Ok(Answer::File { .. })) || !demand::may_fetch(&app, headers);
    let answer = if complete { on_shelf } else { find_upstream(&app, &ask, recursive, on_shelf).await };
    match answer {
        Err(refusal) => refusal.into_response(),
        Ok(Answer::Json(json)) => Json(json).into_response(),
        Ok(Answer::File { path, commit, file }) => send(&path, &commit, &file, method, headers).await,
        Ok(Answer::Coming { listing, file }) => fetch(&app, &listing, &file, method, headers).await,
    }
}

fn find_in(all: &[Snapshot], ask: &Ask, recursive: bool) -> Result<Answer> {
    match &ask.what {
        What::Refs => Ok(Answer::Json(refs(all))),
        What::Info => Ok(Answer::Json(pick(all, &ask.revision)?.info())),
        What::Tree(path) => pick(all, &ask.revision)?.tree(path, recursive).map(Answer::Json),
        What::File(path) => pick(all, &ask.revision)?.file(path),
    }
}

/// The same, with all files the repo has on Hugging Face. Falls back to what's on the shelf.
async fn find_upstream(app: &App, ask: &Ask, recursive: bool, on_shelf: Result<Answer>) -> Result<Answer> {
    let listing = match demand::listing(app, &ask.repo, &ask.revision).await {
        Ok(Some(listing)) => listing,
        Ok(None) => return on_shelf,
        // Offline, a model on the shelf must work as if it had never heard of the other files.
        Err(err) => match on_shelf {
            Err(refusal) if refusal.code != "EntryNotFound" => return Err(Refusal::from(err)),
            _ => return on_shelf,
        },
    };
    let snapshot = [Snapshot::upstream(&listing)];
    let ask = Ask { revision: listing.branch.clone(), ..ask.clone() };
    match find_in(&snapshot, &ask, recursive)? {
        Answer::File { file, .. } => Ok(Answer::Coming { listing, file }),
        answer => Ok(answer),
    }
}

// ---------- what's asked ----------

#[derive(Clone)]
struct Ask {
    repo: String,
    revision: String,
    what: What,
}

#[derive(Clone)]
enum What {
    Info,
    Refs,
    Tree(String),
    File(String),
}

impl Ask {
    fn parse(path: &str) -> Option<Self> {
        let parts: Option<Vec<Cow<str>>> =
            path.trim_matches('/').split('/').map(|part| percent_decode_str(part).decode_utf8().ok()).collect();
        let parts = parts?;
        let parts: Vec<&str> = parts.iter().map(AsRef::as_ref).collect();
        let (api, parts) = match parts.as_slice() {
            ["api", "models", rest @ ..] => (true, rest),
            rest => (false, rest),
        };
        // Most repos are "org/name"; a few old ones only have a name.
        (1..=2.min(parts.len())).find_map(|length| {
            let (repo, action) = parts.split_at(length);
            let (revision, what) = match (api, action) {
                (true, []) if length == 2 || parts.len() == 1 => ("main", What::Info),
                (true, ["revision", revision]) => (*revision, What::Info),
                (true, ["refs"]) => ("main", What::Refs),
                (true, ["tree", revision, path @ ..]) => (*revision, What::Tree(path.join("/"))),
                (false, ["resolve", revision, path @ ..]) if !path.is_empty() => {
                    (*revision, What::File(path.join("/")))
                }
                _ => return None,
            };
            Some(Self { repo: repo.join("/"), revision: revision.to_owned(), what })
        })
    }
}

enum Answer {
    Json(Value),
    File {
        path: PathBuf,
        commit: String,
        file: Offered,
    },
    /// Not here yet.
    Coming {
        listing: Arc<Listing>,
        file: Offered,
    },
}

/// Programs tell these apart by a code in the headers.
struct Refusal {
    status: StatusCode,
    /// Empty if there's no code for it.
    code: &'static str,
    message: String,
}

type Result<T> = std::result::Result<T, Refusal>;

fn refuse<T>(code: &'static str, message: String) -> Result<T> {
    Err(Refusal { status: StatusCode::NOT_FOUND, code, message })
}

impl From<Error> for Refusal {
    fn from(err: Error) -> Self {
        let (status, code) = match (err.message.as_str(), err.status) {
            (hub::NO_SUCH_REVISION, _) => (StatusCode::NOT_FOUND, "RevisionNotFound"),
            (message, _) if message.ends_with(hub::GATED) => (StatusCode::FORBIDDEN, "GatedRepo"),
            (_, StatusCode::NOT_FOUND) => (StatusCode::NOT_FOUND, "RepoNotFound"),
            // Programs try again after this one.
            (_, StatusCode::CONFLICT) => (StatusCode::SERVICE_UNAVAILABLE, ""),
            (_, status) => (status, ""),
        };
        Self { status, code, message: err.message }
    }
}

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        let mut response = (self.status, Json(json!({ "error": self.message }))).into_response();
        if !self.code.is_empty() {
            response.headers_mut().insert("x-error-code", HeaderValue::from_static(self.code));
        }
        if let Ok(message) = HeaderValue::from_str(&self.message) {
            response.headers_mut().insert("x-error-message", message);
        }
        response
    }
}

// ---------- what there is ----------

#[derive(Clone)]
struct Offered {
    path: String,
    size: u64,
    /// The git blob id, or the SHA-256 of a large file. Made up if Hoard has no checksum.
    id: String,
    /// Is `id` a SHA-256?
    large: bool,
}

/// One version of a model.
struct Snapshot {
    dir: PathBuf,
    meta: Meta,
    commit: String,
    files: Vec<Offered>,
}

/// Every finished version of a model, the current one first.
fn versions_of(shelf: &Shelf, repo: &str) -> Result<Vec<Snapshot>> {
    let Some((dir, meta)) = find(shelf, repo) else {
        return refuse("RepoNotFound", format!("{repo} is not on this Hoard"));
    };
    let old = versions::list(&dir).into_iter().map(|v| (v.dir, v.meta));
    let all: Vec<_> = std::iter::once((dir.clone(), meta))
        .chain(old)
        .filter(|(_, meta)| !meta.incomplete)
        .map(|(dir, meta)| Snapshot::read(dir, meta))
        .collect();
    if all.is_empty() {
        return refuse("RepoNotFound", format!("The download of {repo} to this Hoard is not finished"));
    }
    Ok(all)
}

/// The model's folder. Like Hugging Face, this doesn't care about upper and lower case, and still
/// knows a renamed model by its old name.
pub fn find(shelf: &Shelf, repo: &str) -> Option<(PathBuf, Meta)> {
    let folders = shelf.folders();
    let is_named = |dir: &Path, name: &str| {
        dir.file_name().is_some_and(|folder| folder.to_string_lossy().eq_ignore_ascii_case(name))
    };
    let usual = folders.iter().find(|dir| is_named(dir, &storage::folder_for(repo)));
    let with_meta = |dir: &PathBuf| Some((dir.clone(), storage::read_meta(dir)?));
    let matches = |(_, meta): &(PathBuf, Meta)| meta.repo_id.eq_ignore_ascii_case(repo);

    usual
        .and_then(with_meta)
        .filter(matches)
        .or_else(|| folders.iter().filter_map(with_meta).find(matches))
        .or_else(|| usual.and_then(with_meta))
        .or_else(|| {
            // Added by hand.
            let meta = Meta { repo_id: repo.to_owned(), revision: "main".into(), ..Meta::default() };
            usual.map(|dir| (dir.clone(), meta))
        })
}

/// Does this mean the commit? The first characters are enough.
pub fn is_commit(commit: &str, revision: &str) -> bool {
    revision.len() >= 7 && revision.is_ascii() && commit.starts_with(&revision.to_ascii_lowercase())
}

/// A branch, a commit, or the first characters of one.
fn pick<'a>(all: &'a [Snapshot], revision: &str) -> Result<&'a Snapshot> {
    let by_commit = |s: &&Snapshot| is_commit(&s.commit, revision);
    let found = all.iter().find(|s| s.branch() == revision).or_else(|| all.iter().find(by_commit));
    found.map_or_else(
        || {
            let known: Vec<_> = all.iter().map(|s| format!("{} ({})", s.branch(), s.commit)).collect();
            refuse("RevisionNotFound", format!("This Hoard doesn't have {revision}, only {}", known.join(", ")))
        },
        Ok,
    )
}

fn refs(all: &[Snapshot]) -> Value {
    let mut seen = BTreeSet::new();
    let branches: Vec<_> = all
        .iter()
        .filter(|s| seen.insert(s.branch()))
        .map(|s| json!({ "name": s.branch(), "ref": format!("refs/heads/{}", s.branch()), "targetCommit": s.commit }))
        .collect();
    json!({ "branches": branches, "tags": [], "converts": [] })
}

impl Snapshot {
    /// A version that's on Hugging Face.
    fn upstream(listing: &Listing) -> Self {
        let info = &listing.info;
        let files = info.files.iter().map(|f| Offered {
            path: f.path.clone(),
            size: f.size,
            id: f
                .checksum
                .as_ref()
                .map_or_else(|| made_up_id(&format!("{}\0{}", f.path, info.sha)), |c| c.hex().into()),
            large: matches!(f.checksum, Some(Checksum::Sha256(_))),
        });
        let meta = Meta {
            repo_id: info.id.clone(),
            revision: listing.branch.clone(),
            license: info.license.clone(),
            pipeline_tag: info.pipeline_tag.clone(),
            library_name: info.library_name.clone(),
            ..Meta::default()
        };
        Self { dir: PathBuf::new(), meta, commit: info.sha.clone(), files: files.collect() }
    }

    fn read(dir: PathBuf, meta: Meta) -> Self {
        let offered = |path: String| {
            let on_disk = fs::metadata(dir.join(&path)).ok().filter(|m| m.is_file())?;
            let size = on_disk.len();
            let (id, large) = match meta.files.get(&path) {
                Some(record) if record.size != size => return None, // damaged
                record => match record.and_then(|r| r.checksum.as_deref()?.split_once(':')) {
                    Some((kind, id)) => (id.to_owned(), kind == "sha256"),
                    None => {
                        (made_up_id(&format!("{path}\0{size}\0{}.{}", on_disk.mtime(), on_disk.mtime_nsec())), false)
                    }
                },
            };
            Some(Offered { path, size, id, large })
        };
        let files: Vec<_> = versions::paths(&dir, &meta).into_iter().filter_map(offered).collect();
        let commit = meta.sha.clone().unwrap_or_else(|| {
            made_up_id(&files.iter().map(|f| format!("{}\0{}\0", f.path, f.id)).collect::<String>())
        });
        Self { dir, meta, commit, files }
    }

    fn branch(&self) -> &str {
        if self.meta.revision.is_empty() { "main" } else { &self.meta.revision }
    }

    fn info(&self) -> Value {
        let files: Vec<_> = self
            .files
            .iter()
            .map(|f| {
                let mut file = json!({ "rfilename": f.path, "size": f.size, "blobId": f.blob_id() });
                if f.large {
                    file["lfs"] = json!({ "sha256": f.id, "size": f.size, "pointerSize": f.pointer().len() });
                }
                file
            })
            .collect();
        let meta = &self.meta;
        let tags: Vec<_> = meta
            .library_name
            .iter()
            .chain(&meta.pipeline_tag)
            .cloned()
            .chain(meta.license.iter().map(|license| format!("license:{license}")))
            .collect();
        json!({
            "id": meta.repo_id, "modelId": meta.repo_id, "sha": self.commit, "private": false, "gated": false,
            "disabled": false, "downloads": 0, "likes": 0, "tags": tags, "pipeline_tag": meta.pipeline_tag,
            "library_name": meta.library_name, "cardData": { "license": meta.license }, "siblings": files,
        })
    }

    /// The files in a folder ("" for the whole model).
    fn tree(&self, folder: &str, recursive: bool) -> Result<Value> {
        let prefix = if folder.is_empty() { String::new() } else { format!("{folder}/") };
        let mut folders = BTreeSet::new();
        let mut files = Vec::new();
        for file in &self.files {
            let Some(rest) = file.path.strip_prefix(&prefix) else { continue };
            let inner = rest.match_indices('/').map(|(at, _)| &file.path[..prefix.len() + at]);
            if recursive {
                folders.extend(inner);
            } else if let Some(first) = inner.into_iter().next() {
                folders.insert(first);
                continue;
            }
            let mut entry = json!({ "type": "file", "oid": file.blob_id(), "size": file.size, "path": file.path });
            if file.large {
                entry["lfs"] = json!({ "oid": file.id, "size": file.size, "pointerSize": file.pointer().len() });
            }
            files.push(entry);
        }
        if files.is_empty() && folders.is_empty() && !folder.is_empty() {
            return refuse("EntryNotFound", format!("{folder} does not exist in this version"));
        }
        let folders = folders
            .into_iter()
            .map(|path| json!({ "type": "directory", "oid": made_up_id(path), "size": 0, "path": path }));
        Ok(folders.chain(files).collect())
    }

    fn file(&self, path: &str) -> Result<Answer> {
        // Only files from the list, so a path can't lead anywhere else.
        match self.files.iter().find(|f| f.path == path) {
            Some(file) => {
                Ok(Answer::File { path: self.dir.join(path), commit: self.commit.clone(), file: file.clone() })
            }
            None => refuse("EntryNotFound", format!("{path} is not saved on this Hoard")),
        }
    }
}

impl Offered {
    /// What git stores in place of a large file.
    fn pointer(&self) -> String {
        format!("version https://git-lfs.github.com/spec/v1\noid sha256:{}\nsize {}\n", self.id, self.size)
    }

    fn blob_id(&self) -> String {
        if !self.large {
            return self.id.clone();
        }
        let pointer = self.pointer();
        made_up_id(&format!("blob {}\0{pointer}", pointer.len()))
    }
}

/// Looks like a git id, and stays the same as long as the input does.
fn made_up_id(from: &str) -> String {
    hex(&Sha1::digest(from))
}

// ---------- sending a file ----------

async fn send(path: &Path, commit: &str, file: &Offered, method: &Method, headers: &HeaderMap) -> Response {
    let opened = async {
        let opened = tokio::fs::File::open(path).await?;
        let size = opened.metadata().await?.len();
        Ok::<_, std::io::Error>((opened, size))
    };
    let mut content = match opened.await {
        Ok((content, size)) if size == file.size => content,
        // It was replaced just now.
        Ok(_) => return Error::conflict("This file is changing. Try again.").into_response(),
        Err(err) => return Error::io("read", path, err).into_response(),
    };
    let reply = Reply::to(commit, file, method, headers);
    let Some((start, length)) = reply.wants else { return reply.without_body() };
    if start > 0
        && let Err(err) = content.seek(SeekFrom::Start(start)).await
    {
        return Error::io("read", path, err).into_response();
    }
    reply.with(Body::from_stream(ReaderStream::with_capacity(content.take(length), READ_BLOCK)))
}

/// Send a file that's still on Hugging Face, and keep it.
async fn fetch(app: &App, listing: &Listing, file: &Offered, method: &Method, headers: &HeaderMap) -> Response {
    let info = &listing.info;
    let reply = Reply::to(&info.sha, file, method, headers);
    let Some((start, length)) = reply.wants else { return reply.without_body() };
    let Some(wanted) = info.files.iter().find(|f| f.path == file.path) else {
        return Error::not_found("Not found").into_response();
    };
    // On its own task, so a program that hangs up doesn't leave a download half started.
    let (jobs, info, branch, wanted) = (app.jobs.clone(), info.clone(), listing.branch.clone(), wanted.clone());
    let pinned = listing.pinned;
    let coming = tokio::spawn(async move { jobs.demand(&info, &branch, pinned, &wanted).await });
    let body = match coming.await {
        Ok(Ok(coming)) => Tail::new(coming, start, length).into_body().await,
        Ok(Err(err)) => Err(err),
        Err(err) => Err(Error::internal(format!("Internal error: {err}"))),
    };
    match body {
        Ok(body) => reply.with(body),
        Err(err) => Refusal::from(err).into_response(),
    }
}

/// How to answer a request for a file, apart from its content.
struct Reply {
    status: StatusCode,
    headers: HeaderMap,
    /// First byte and length of what to send, if anything.
    wants: Option<(u64, u64)>,
}

impl Reply {
    fn to(commit: &str, file: &Offered, method: &Method, headers: &HeaderMap) -> Self {
        let etag = format!("\"{}\"", file.id);
        let mut answer = HeaderMap::new();
        let mut set = |name: &'static str, value: &str| {
            if let Ok(value) = HeaderValue::from_str(value) {
                answer.insert(name, value);
            }
        };
        set("etag", &etag);
        set("x-repo-commit", commit);
        set("accept-ranges", "bytes");
        // Never a type a browser would open: these files come from strangers.
        set("content-type", "application/octet-stream");
        set("content-disposition", "attachment");

        let range = headers.get(header::RANGE).filter(|_| method == Method::GET);
        let still_same = headers.get(header::IF_RANGE).is_none_or(|v| v.as_bytes() == etag.as_bytes());
        let range = range.filter(|_| still_same).and_then(|v| parse_range(v.to_str().ok()?, file.size));
        let (status, start, length) = match range {
            None => (StatusCode::OK, 0, file.size),
            Some(None) => {
                set("content-range", &format!("bytes */{}", file.size));
                return Self { status: StatusCode::RANGE_NOT_SATISFIABLE, headers: answer, wants: None };
            }
            Some(Some((start, end))) => {
                set("content-range", &format!("bytes {start}-{end}/{}", file.size));
                (StatusCode::PARTIAL_CONTENT, start, end - start + 1)
            }
        };
        set("content-length", &length.to_string());
        Self { status, headers: answer, wants: (method != Method::HEAD).then_some((start, length)) }
    }

    fn without_body(self) -> Response {
        (self.status, self.headers).into_response()
    }

    fn with(self, body: Body) -> Response {
        (self.status, self.headers, body).into_response()
    }
}

/// First and last byte of a Range header. None: not a range we know, so send everything.
/// Some(None): outside the file.
fn parse_range(range: &str, size: u64) -> Option<Option<(u64, u64)>> {
    let (start, end) = range.strip_prefix("bytes=")?.split_once('-')?;
    let (start, end) = if start.is_empty() {
        let last: u64 = end.parse().ok()?;
        if last == 0 {
            return Some(None);
        }
        (size.saturating_sub(last), size.saturating_sub(1))
    } else {
        let start: u64 = start.parse().ok()?;
        let end = if end.is_empty() { u64::MAX } else { end.parse().ok()? };
        if end < start {
            return None;
        }
        (start, end.min(size.saturating_sub(1)))
    };
    Some((start < size).then_some((start, end)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges() {
        assert_eq!(parse_range("bytes=0-", 10), Some(Some((0, 9))));
        assert_eq!(parse_range("bytes=3-5", 10), Some(Some((3, 5))));
        assert_eq!(parse_range("bytes=3-99", 10), Some(Some((3, 9))));
        assert_eq!(parse_range("bytes=-4", 10), Some(Some((6, 9))));
        assert_eq!(parse_range("bytes=-40", 10), Some(Some((0, 9))));
        for outside in ["bytes=10-", "bytes=-0"] {
            assert_eq!(parse_range(outside, 10), Some(None), "{outside}");
        }
        assert_eq!(parse_range("bytes=0-", 0), Some(None));
        for unknown in ["bytes=1-2,4-5", "bytes=5-3", "lines=1-2", "bytes=x-"] {
            assert_eq!(parse_range(unknown, 10), None, "{unknown}");
        }
    }

    #[test]
    fn paths() {
        let parse = |path: &str| {
            Ask::parse(path).map(|ask| {
                let what = match ask.what {
                    What::Info => "info".to_owned(),
                    What::Refs => "refs".to_owned(),
                    What::Tree(path) => format!("tree {path}"),
                    What::File(path) => format!("file {path}"),
                };
                format!("{} @ {}: {what}", ask.repo, ask.revision)
            })
        };
        for (path, expected) in [
            ("/api/models/a/b", "a/b @ main: info"),
            ("/api/models/gpt2", "gpt2 @ main: info"),
            ("/api/models/a/b/revision/refs%2Fpr%2F1", "a/b @ refs/pr/1: info"),
            ("/api/models/gpt2/revision/v1", "gpt2 @ v1: info"),
            ("/api/models/a/b/refs", "a/b @ main: refs"),
            ("/api/models/gpt2/refs", "gpt2 @ main: refs"),
            ("/api/models/a/b/tree/main", "a/b @ main: tree "),
            ("/api/models/a/b/tree/main/x/y", "a/b @ main: tree x/y"),
            ("/a/b/resolve/main/x/y%20z.bin", "a/b @ main: file x/y z.bin"),
            ("/gpt2/resolve/main/config.json", "gpt2 @ main: file config.json"),
        ] {
            assert_eq!(parse(path).as_deref(), Some(expected), "{path}");
        }
        for other in ["/", "/a/b", "/api/models", "/a/b/resolve/main", "/datasets/a/b/resolve/main/x", "/api/x/y/refs"]
        {
            assert_eq!(parse(other), None, "{other}");
        }
    }
}
