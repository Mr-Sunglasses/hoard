//! The HTTP API (see docs/API.md) and the web UI. Routes stay thin: they check input and
//! call `hub`, `storage`, `jobs`, `verify` or `versions`.

use std::{fs, sync::Arc};

use axum::{
    Json, Router,
    body::Bytes,
    extract::{
        Path, Query, State,
        rejection::{JsonRejection, QueryRejection},
    },
    http::{HeaderMap, StatusCode, header},
    middleware,
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use rust_embed::RustEmbed;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    App,
    checksum::hex,
    claims::Use,
    error::{Error, Result, blocking},
    guard,
    hub::{self, Search, SearchResult, TokenOwner},
    jobs::{self, JobView},
    mirror, selection,
    storage::{self, FileEntry, Meta},
    verify::{self, CheckView},
    versions::{self, VersionView},
};

type S = State<Arc<App>>;

pub fn router(app: Arc<App>) -> Router {
    let guarded = app.clone();
    Router::new()
        .route("/", get(|headers: HeaderMap| async move { asset("index.html", &headers) }))
        .route(
            "/static/{*path}",
            get(|Path(path): Path<String>, headers: HeaderMap| async move { asset(&path, &headers) }),
        )
        .route("/healthz", get(|| async { ok() }))
        .route("/api/search", get(search))
        .route("/api/repo", get(repo))
        .route("/api/repo/history", get(repo_history))
        .route("/api/downloads", get(list_downloads).post(start_download))
        .route("/api/downloads/clear", post(clear_downloads))
        .route("/api/downloads/{id}", delete(stop_download))
        .route("/api/library", get(library))
        .route("/api/library/{name}", delete(delete_model))
        .route("/api/library/{name}/files", get(model_files))
        .route("/api/library/{name}/check", get(check_update))
        .route("/api/library/{name}/changes", get(update_changes))
        .route("/api/library/{name}/update", post(update_model))
        .route("/api/library/{name}/verify", get(check_status).post(check_files))
        .route("/api/library/{name}/repair", post(repair))
        .route("/api/library/{name}/versions", get(list_versions))
        .route("/api/library/{name}/versions/{sha}", delete(delete_version).put(annotate_version))
        .route("/api/library/{name}/versions/{sha}/restore", post(restore_version))
        .route("/api/settings/token", get(token_status).put(save_token).delete(remove_token))
        // Everything else may be another program asking for a model.
        .fallback(mirror::answer)
        .with_state(app)
        .layer(middleware::from_fn_with_state(guarded, guard::guard))
}

fn ok() -> Json<Value> {
    Json(json!({ "ok": true }))
}

// ---------- web UI ----------

/// What `npm run build` made in ui/, built into the binary. (Debug builds read it from disk.)
#[derive(RustEmbed)]
#[folder = "ui/dist/"]
#[allow_missing = true] // the server can be worked on without Node.js
struct Ui;

fn asset(path: &str, headers: &HeaderMap) -> Response {
    let Some(file) = Ui::get(path) else {
        let message = if path == "index.html" { "The web UI isn't built: see CONTRIBUTING.md" } else { "Not found" };
        return Error::not_found(message).into_response();
    };
    // Files in assets/ have a hash of their content in their name, so they never change. Browsers
    // check the others every time (cheap 304s), so an update shows up at once.
    let cache = if path.starts_with("assets/") { "public, max-age=31536000, immutable" } else { "no-cache" };
    let etag = format!("\"{}\"", &hex(&file.metadata.sha256_hash())[..32]);
    let known = headers.get(header::IF_NONE_MATCH).and_then(|v| v.to_str().ok());
    let caching = [(header::CACHE_CONTROL, cache.to_owned()), (header::ETAG, etag.clone())];
    // A proxy that compresses may turn the tag into a weak one: W/"…"
    if known.is_some_and(|tags| tags.split(',').any(|t| t.trim().trim_start_matches("W/") == etag)) {
        return (StatusCode::NOT_MODIFIED, caching).into_response();
    }
    let mime = file.metadata.mimetype();
    let content_type = if mime.starts_with("text/") { format!("{mime}; charset=utf-8") } else { mime.to_owned() };
    (caching, [(header::CONTENT_TYPE, content_type)], file.data).into_response()
}

// ---------- browse ----------

#[derive(Deserialize)]
#[serde(default)]
struct SearchParams {
    q: String,
    sort: String,
    task: String,
    limit: u32,
}

impl Default for SearchParams {
    fn default() -> Self {
        Self { q: String::new(), sort: "downloads".into(), task: String::new(), limit: 30 }
    }
}

async fn search(State(app): S, params: Result<Query<SearchParams>, QueryRejection>) -> Result<Json<Vec<SearchResult>>> {
    let Query(SearchParams { q, sort, task, limit }) = params?;
    Ok(Json(app.hub.search(Search { query: q.trim(), task: &task, sort: &sort, limit }).await?))
}

#[derive(Deserialize)]
struct RepoParams {
    repo_id: String,
    #[serde(default)]
    revision: String,
}

fn or_main(revision: &str) -> &str {
    if revision.trim().is_empty() { "main" } else { revision.trim() }
}

async fn repo(State(app): S, params: Result<Query<RepoParams>, QueryRejection>) -> Result<Json<Value>> {
    let Query(params) = params?;
    let info = app.hub.model_info(params.repo_id.trim(), or_main(&params.revision)).await?;
    let (shelf, id) = (app.shelf.clone(), info.id.clone());
    let ours = blocking(move || {
        let dir = shelf.models_dir.join(shelf.folder_of(&id));
        Ok(storage::read_meta(&dir).filter(|m| m.repo_id == id))
    })
    .await?;
    let files: Vec<_> = info
        .files
        .iter()
        .map(|f| {
            json!({ "path": f.path, "size": f.size, "pickle": storage::is_pickle(&f.path),
                    "always_saved": selection::always_saved(&f.path) })
        })
        .collect();
    Ok(Json(json!({
        "id": info.id,
        "sha": info.sha,
        "gated": info.gated,
        "pipeline_tag": info.pipeline_tag,
        "library_name": info.library_name,
        "license": info.license,
        "downloads": info.downloads,
        "likes": info.likes,
        "files": files,
        "in_library": ours.as_ref().is_some_and(|m| !m.incomplete),
        "local_sha": ours.as_ref().and_then(|m| m.sha.as_deref()),
        "local_pinned": ours.as_ref().is_some_and(|m| m.pinned),
        "security": info.security,
    })))
}

/// The versions of a repo someone could download.
async fn repo_history(State(app): S, params: Result<Query<RepoParams>, QueryRejection>) -> Result<Json<Value>> {
    let Query(params) = params?;
    let repo_id = params.repo_id.trim();
    let (refs, commits) = tokio::try_join!(app.hub.refs(repo_id), app.hub.commits(repo_id, or_main(&params.revision)))?;
    Ok(Json(json!({ "refs": refs, "commits": commits })))
}

// ---------- downloads ----------

#[derive(Deserialize)]
struct DownloadRequest {
    repo_id: String,
    /// The branch to follow.
    revision: Option<String>,
    /// An exact commit of it. The model stays there until it's unpinned.
    commit: Option<String>,
    /// Keep the version this replaces? KEEP_VERSIONS decides if it's left out.
    keep: Option<bool>,
    /// Exact file paths or patterns; None means the whole repo.
    include: Option<Vec<String>>,
}

async fn start_download(State(app): S, body: Result<Json<DownloadRequest>, JsonRejection>) -> Result<Json<JobView>> {
    let Json(request) = body?;
    let revision = or_main(request.revision.as_deref().unwrap_or("")).to_owned();
    let commit = request.commit.as_deref().map(str::trim).filter(|commit| !commit.is_empty());
    if commit.is_some_and(|commit| !versions::is_sha(commit)) {
        return Err(Error::bad_request("A commit is made of the digits 0-9 and the letters a-f"));
    }
    let request = jobs::Request {
        repo_id: request.repo_id.trim(),
        revision: &revision,
        include: request.include,
        commit,
        pinned: commit.is_some(),
        keep: request.keep,
        ..jobs::Request::default()
    };
    let job = app.jobs.start(request).await?;
    if commit.is_none() {
        app.upstream.note(&job.name, &job.repo_id, &job.revision, &job.sha).await;
    }
    Ok(Json(job))
}

async fn list_downloads(State(app): S) -> Json<Vec<JobView>> {
    Json(app.jobs.all())
}

async fn stop_download(State(app): S, Path(id): Path<String>) -> Result<Json<Value>> {
    app.jobs.cancel(&id).await?;
    Ok(ok())
}

async fn clear_downloads(State(app): S) -> Json<Value> {
    app.jobs.clear_finished();
    ok()
}

// ---------- library ----------

#[derive(Deserialize)]
struct LibraryParams {
    /// Scan every folder again instead of using remembered summaries.
    #[serde(default)]
    refresh: bool,
}

async fn library(State(app): S, params: Result<Query<LibraryParams>, QueryRejection>) -> Result<Json<Value>> {
    let Query(LibraryParams { refresh }) = params?;
    blocking(move || {
        if refresh {
            app.shelf.forget_all();
        }
        let models: Vec<_> = app
            .shelf
            .folders()
            .iter()
            .map(|dir| {
                let name = dir.file_name().unwrap_or_default().to_string_lossy();
                let mut model = app.shelf.summary(dir);
                model.insert("downloading".into(), app.claims.holds(&name, Use::Download).into());
                let text = |key: &str| model.get(key).and_then(Value::as_str);
                let upstream = app.upstream.view(
                    &name,
                    text("repo_id").unwrap_or(""),
                    text("revision").unwrap_or(""),
                    text("sha"),
                );
                model.insert("upstream".into(), upstream.into());
                model
            })
            .collect();
        Ok(Json(json!({
            "models_dir": app.config.models_dir.to_string_lossy(),
            "models": models,
            "keep_versions": app.config.keep_versions,
            "disk": app.shelf.disk()?,
            "problems": app.shelf.setup_problems(),
        })))
    })
    .await
}

async fn model_files(State(app): S, Path(name): Path<String>) -> Result<Json<Vec<FileEntry>>> {
    blocking(move || {
        let dir = storage::existing_model_dir(&app.config.models_dir, &name)?;
        Ok(Json(storage::list_files(&dir)))
    })
    .await
}

/// Folders copied in by hand can't be checked or updated: Hoard doesn't know where they came from.
async fn managed_meta(app: &Arc<App>, name: String) -> Result<Meta> {
    let models_dir = app.config.models_dir.clone();
    blocking(move || {
        storage::read_meta(&storage::existing_model_dir(&models_dir, &name)?)
            .ok_or_else(|| Error::bad_request("This folder was not downloaded by Hoard"))
    })
    .await
}

async fn check_update(State(app): S, Path(name): Path<String>) -> Result<Json<Value>> {
    let meta = managed_meta(&app, name.clone()).await?;
    Ok(Json(app.upstream.check(&name, &meta).await?))
}

/// What an update would change, so people can decide whether they want it.
async fn update_changes(State(app): S, Path(name): Path<String>) -> Result<Json<Value>> {
    let mut meta = managed_meta(&app, name.clone()).await?;
    meta.revision = or_main(&meta.revision).to_owned();
    let (repo_id, local) = (meta.repo_id.clone(), meta.sha.clone());
    let changes = app.jobs.preview(&name, meta).await?;
    // Nice to have, so not worth failing for.
    let mut commits = app.hub.commits(&repo_id, &changes.sha).await.unwrap_or_default();
    commits.truncate(commits.iter().position(|c| Some(&c.sha) == local.as_ref()).unwrap_or(commits.len()));
    let mut answer = json!(changes);
    answer["commits"] = json!(commits);
    Ok(Json(answer))
}

#[derive(Default, Deserialize)]
struct UpdateRequest {
    /// Keep the version this replaces? KEEP_VERSIONS decides if it's left out.
    keep: Option<bool>,
}

/// Fetch the newest revision, or the missing files of an unfinished model.
async fn update_model(State(app): S, Path(name): Path<String>, body: Bytes) -> Result<Json<JobView>> {
    // The body is optional, whatever the Content-Type says.
    let UpdateRequest { keep } = match &body[..] {
        [] => UpdateRequest::default(),
        json => serde_json::from_slice(json).map_err(|e| Error::bad_request(format!("Unreadable request: {e}")))?,
    };
    let meta = managed_meta(&app, name.clone()).await?;
    // Finish a pinned version as it is, rather than going on to the newest.
    let commit = meta.sha.as_deref().filter(|_| meta.pinned && meta.incomplete);
    let request = jobs::Request {
        repo_id: &meta.repo_id,
        folder: Some(&name),
        revision: or_main(&meta.revision),
        include: meta.include,
        commit,
        keep,
        ..jobs::Request::default()
    };
    let job = app.jobs.start(request).await?;
    if commit.is_none() {
        app.upstream.note(&job.name, &job.repo_id, &job.revision, &job.sha).await;
    }
    Ok(Json(job))
}

async fn check_files(State(app): S, Path(name): Path<String>) -> Result<Json<CheckView>> {
    let dir = storage::existing_model_dir(&app.config.models_dir, &name)?;
    let claim = app.claims.claim(&name, Use::Check)?;
    let meta = managed_meta(&app, name.clone()).await?;
    if meta.incomplete {
        return Err(Error::conflict("Finish the download before checking the files"));
    }
    Ok(Json(app.checks.start(&name, dir, meta, claim)))
}

async fn check_status(State(app): S, Path(name): Path<String>) -> Result<Json<CheckView>> {
    let status = app.checks.status(&name);
    Ok(Json(status.ok_or_else(|| Error::not_found("This model hasn't been checked yet"))?))
}

/// Download the files the last check found damaged or missing again, from the same commit.
async fn repair(State(app): S, Path(name): Path<String>) -> Result<Json<JobView>> {
    let meta = managed_meta(&app, name.clone()).await?;
    let check = app.checks.status(&name).filter(|c| c.status == verify::Status::Done && !c.problems.is_empty());
    let check = check.ok_or_else(|| Error::bad_request("Check the files first; there's nothing to repair"))?;
    let request = jobs::Request {
        repo_id: &meta.repo_id,
        folder: Some(&name),
        revision: or_main(&meta.revision),
        include: meta.include,
        commit: meta.sha.as_deref(),
        again: check.problems.into_iter().map(|p| p.path).collect(),
        ..jobs::Request::default()
    };
    Ok(Json(app.jobs.start(request).await?))
}

async fn delete_model(State(app): S, Path(name): Path<String>) -> Result<Json<Value>> {
    let dir = storage::existing_model_dir(&app.config.models_dir, &name)?;
    let claim = app.claims.claim(&name, Use::Delete)?;
    blocking(move || {
        let _claim = claim;
        // For a symlink, remove only the link: what it points to isn't inside the models folder.
        let result = if dir.is_symlink() { fs::remove_file(&dir) } else { fs::remove_dir_all(&dir) };
        app.shelf.forget(&name);
        app.checks.forget(&name);
        app.upstream.forget(&name);
        result.map_err(|e| Error::io("delete", &dir, e))?;
        Ok(ok())
    })
    .await
}

async fn list_versions(State(app): S, Path(name): Path<String>) -> Result<Json<Vec<VersionView>>> {
    blocking(move || {
        let dir = storage::existing_model_dir(&app.config.models_dir, &name)?;
        Ok(Json(versions::views(&dir)))
    })
    .await
}

/// Make an old version the current one. Works offline.
async fn restore_version(State(app): S, Path((name, sha)): Path<(String, String)>) -> Result<Json<Value>> {
    let restored = change_versions(&app, name.clone(), move |dir| versions::restore(dir, &sha)).await;
    app.checks.forget(&name); // also if it stopped halfway
    restored.map(|()| ok())
}

async fn delete_version(State(app): S, Path((name, sha)): Path<(String, String)>) -> Result<Json<Value>> {
    change_versions(&app, name, move |dir| versions::delete(dir, &sha)).await?;
    Ok(ok())
}

#[derive(Deserialize)]
struct Annotation {
    pinned: Option<bool>,
    /// Empty removes it.
    note: Option<String>,
}

/// Pin the current or an old version, or write a note on it.
async fn annotate_version(
    State(app): S,
    Path((name, sha)): Path<(String, String)>,
    body: Result<Json<Annotation>, JsonRejection>,
) -> Result<Json<Value>> {
    let Json(Annotation { pinned, note }) = body?;
    change_versions(&app, name, move |dir| versions::annotate(dir, &sha, pinned, note.as_deref())).await?;
    Ok(ok())
}

async fn change_versions(
    app: &Arc<App>,
    name: String,
    change: impl FnOnce(&std::path::Path) -> Result<()> + Send + 'static,
) -> Result<()> {
    let dir = storage::existing_model_dir(&app.config.models_dir, &name)?;
    let claim = app.claims.claim(&name, Use::Versions)?;
    let shelf = app.shelf.clone();
    blocking(move || {
        let _claim = claim;
        let result = change(&dir);
        shelf.forget(&name);
        result
    })
    .await
}

// ---------- settings ----------
// The token is never sent back to the browser, only who it belongs to.

fn token_json(owner: TokenOwner) -> Value {
    json!({ "user": owner.user, "token_name": owner.token_name, "role": owner.role })
}

async fn token_status(State(app): S) -> Json<Value> {
    let token = app.hub.token();
    let mut status = json!({
        "source": token.as_ref().map(|_| if app.hub.has_env_token() { "env" } else { "ui" }),
        "ui_writable": !app.hub.has_env_token(),
        // Lets the UI warn when anyone on the network could use the token.
        "protected": app.config.app_password.is_some(),
    });
    if let Some(token) = token {
        status["hint"] = hub::token_hint(&token).into();
        match app.hub.token_owner(&token).await {
            Ok(Some(owner)) => {
                status["valid"] = true.into();
                status.as_object_mut().unwrap().extend(token_json(owner).as_object().unwrap().clone());
            }
            Ok(None) => status["valid"] = false.into(),
            // We couldn't ask, which says nothing about the token.
            Err(err) => {
                status["valid"] = Value::Null;
                status["error"] = err.message.into();
            }
        }
    }
    Json(status)
}

#[derive(Deserialize)]
struct TokenRequest {
    token: String,
}

async fn save_token(State(app): S, body: Result<Json<TokenRequest>, JsonRejection>) -> Result<Json<Value>> {
    if app.hub.has_env_token() {
        return Err(Error::conflict("HF_TOKEN is set on the server, remove it there first to manage the token here"));
    }
    let Json(request) = body?;
    let token = request.token.trim().to_owned();
    if !hub::looks_like_token(&token) {
        return Err(Error::bad_request("That doesn't look like a Hugging Face token (they start with hf_)"));
    }
    let owner = app.hub.token_owner(&token).await?.ok_or_else(|| {
        Error::bad_request("Hugging Face rejected this token. Check that it's copied correctly and not revoked")
    })?;
    let config_dir = app.config.config_dir.clone();
    blocking(move || app.hub.save_token(&token).map_err(|e| Error::io("save the token in", &config_dir, e))).await?;
    let mut saved = token_json(owner);
    saved["ok"] = true.into();
    Ok(Json(saved))
}

async fn remove_token(State(app): S) -> Result<Json<Value>> {
    if app.hub.has_env_token() {
        return Err(Error::conflict("This token comes from HF_TOKEN on the server and can only be removed there"));
    }
    blocking(move || app.hub.remove_token()).await?;
    Ok(ok())
}
