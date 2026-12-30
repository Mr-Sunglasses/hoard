//! Talking to Hugging Face: which token to use, the API, and readable errors.
//!
//! Token order: the HF_TOKEN environment variable (set by the server admin) wins,
//! then a token saved from the UI in CONFIG_DIR/hf_token.

use std::{
    fs, io,
    path::PathBuf,
    sync::Mutex,
    time::{Duration, Instant},
};

use axum::http::StatusCode;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use reqwest::{Client, RequestBuilder, Response, header};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    checksum::Checksum,
    config::Config,
    error::{Error, Result},
    storage,
};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const API_TIMEOUT: Duration = Duration::from_secs(20);
/// A download that receives nothing for this long is considered broken, and retried.
const STALL_TIMEOUT: Duration = Duration::from_secs(60);
/// Hugging Face limits how often a token may be looked up, and the UI asks on every page load.
const OWNER_CACHE: Duration = Duration::from_secs(600);

/// How far back the list of commits goes.
const COMMITS: u32 = 50;

const URL_PART: &AsciiSet = &NON_ALPHANUMERIC.remove(b'-').remove(b'_').remove(b'.').remove(b'~');

pub struct Hub {
    http: Client,
    endpoint: String,
    env_token: Option<String>,
    token_file: PathBuf,
    owner: Mutex<Option<(String, Instant, TokenOwner)>>,
}

#[derive(Clone, Debug, Serialize)]
pub struct TokenOwner {
    pub user: Option<String>,
    pub token_name: Option<String>,
    pub role: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RepoFile {
    pub path: String,
    pub size: u64,
    pub checksum: Option<Checksum>,
}

#[derive(Clone, Debug)]
pub struct ModelInfo {
    pub id: String,
    pub sha: String,
    /// false, "auto" or "manual"
    pub gated: Value,
    pub pipeline_tag: Option<String>,
    pub library_name: Option<String>,
    pub license: Option<String>,
    pub downloads: Option<u64>,
    pub likes: Option<u64>,
    pub files: Vec<RepoFile>,
    pub security: Security,
}

/// Hugging Face's own malware and pickle scan of a repo.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Security {
    pub scanned: bool,
    pub issues: Vec<SecurityIssue>,
}

#[derive(Clone, Debug, Serialize)]
pub struct SecurityIssue {
    pub path: String,
    pub level: Option<String>,
}

impl ModelInfo {
    pub fn is_gated(&self) -> bool {
        !matches!(self.gated, Value::Null | Value::Bool(false))
    }
}

/// One search result, passed on to the browser under the names the UI expects.
#[derive(Debug, Serialize, Deserialize)]
pub struct SearchResult {
    id: String,
    downloads: Option<u64>,
    likes: Option<u64>,
    pipeline_tag: Option<String>,
    library_name: Option<String>,
    #[serde(alias = "lastModified")]
    last_modified: Option<String>,
}

pub struct Search<'a> {
    pub query: &'a str,
    pub task: &'a str,
    pub sort: &'a str,
    pub limit: u32,
}

/// Does Hugging Face still have a model?
pub enum Found {
    /// Under this id, which differs from the one asked for if it was renamed.
    Yes { id: String, sha: String },
    /// Deleted, taken down, or private now. Hugging Face doesn't say which.
    Gone,
}

/// One commit of a repo.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Commit {
    #[serde(rename(deserialize = "id"))]
    pub sha: String,
    #[serde(default)]
    title: String,
    date: Option<String>,
}

/// The names a repo gives to commits.
#[derive(Debug, Serialize, Deserialize)]
pub struct Refs {
    #[serde(default)]
    branches: Vec<Ref>,
    #[serde(default)]
    tags: Vec<Ref>,
}

#[derive(Debug, Serialize, Deserialize)]
struct Ref {
    name: String,
}

// What Hugging Face sends for one model.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawModel {
    id: String,
    sha: Option<String>,
    #[serde(default)]
    gated: Value,
    #[serde(rename = "pipeline_tag")]
    pipeline_tag: Option<String>,
    #[serde(rename = "library_name")]
    library_name: Option<String>,
    #[serde(default)]
    card_data: Value,
    downloads: Option<u64>,
    likes: Option<u64>,
    #[serde(default)]
    disabled: bool,
    #[serde(default)]
    security_repo_status: Value,
    #[serde(default)]
    siblings: Vec<RawFile>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawFile {
    rfilename: String,
    size: Option<u64>,
    blob_id: Option<String>,
    lfs: Option<RawLfs>,
}

#[derive(Deserialize)]
struct RawLfs {
    sha256: Option<String>,
}

impl Hub {
    pub fn new(config: &Config) -> Self {
        let http = Client::builder()
            .user_agent(concat!("hoard/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(CONNECT_TIMEOUT)
            .read_timeout(STALL_TIMEOUT)
            .build()
            .expect("the HTTP client can be created");
        Self {
            http,
            endpoint: config.hf_endpoint.clone(),
            env_token: config.env_token.clone(),
            token_file: config.config_dir.join("hf_token"),
            owner: Mutex::new(None),
        }
    }

    // ---------- token ----------

    pub fn has_env_token(&self) -> bool {
        self.env_token.is_some()
    }

    fn saved_token(&self) -> Option<String> {
        let token = fs::read_to_string(&self.token_file).ok()?.trim().to_owned();
        (!token.is_empty()).then_some(token)
    }

    pub fn token(&self) -> Option<String> {
        self.env_token.clone().or_else(|| self.saved_token())
    }

    /// Owner-only (0600).
    pub fn save_token(&self, token: &str) -> io::Result<()> {
        if let Some(dir) = self.token_file.parent() {
            fs::create_dir_all(dir)?;
        }
        storage::write_atomic(&self.token_file, token.as_bytes(), 0o600)
    }

    pub fn remove_token(&self) -> Result<()> {
        match fs::remove_file(&self.token_file) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(Error::io("remove", &self.token_file, e)),
            _ => Ok(()),
        }
    }

    /// Ask Hugging Face who a token belongs to. None means the token was rejected;
    /// an error means we couldn't find out.
    pub async fn token_owner(&self, token: &str) -> Result<Option<TokenOwner>> {
        if let Some((known, at, owner)) = &*self.owner.lock().unwrap()
            && known == token
            && at.elapsed() < OWNER_CACHE
        {
            return Ok(Some(owner.clone()));
        }
        let request = self.http.get(format!("{}/api/whoami-v2", self.endpoint)).bearer_auth(token);
        let response = send(request.timeout(API_TIMEOUT)).await?;
        if matches!(response.status().as_u16(), 401 | 403) {
            return Ok(None);
        }
        let who: Value = read_json(check(response)?).await?;
        let text = |path: &str| who.pointer(path).and_then(Value::as_str).map(str::to_owned);
        let owner = TokenOwner {
            user: text("/name"),
            token_name: text("/auth/accessToken/displayName"),
            role: text("/auth/accessToken/role"),
        };
        *self.owner.lock().unwrap() = Some((token.to_owned(), Instant::now(), owner.clone()));
        Ok(Some(owner))
    }

    // ---------- API ----------

    fn get(&self, url: String) -> RequestBuilder {
        let request = self.http.get(url);
        match self.token() {
            Some(token) => request.bearer_auth(token),
            None => request,
        }
    }

    pub async fn search(&self, search: Search<'_>) -> Result<Vec<SearchResult>> {
        let sort = match search.sort {
            "likes" => "likes",
            "last_modified" => "lastModified",
            "trending_score" => "trendingScore",
            "created_at" => "createdAt",
            _ => "downloads",
        };
        let limit = search.limit.clamp(1, 100).to_string();
        let mut query = vec![("sort", sort), ("limit", &limit)];
        for field in ["downloads", "likes", "pipeline_tag", "library_name", "lastModified"] {
            query.push(("expand", field));
        }
        if !search.query.is_empty() {
            query.push(("search", search.query));
        }
        if !search.task.is_empty() {
            query.push(("pipeline_tag", search.task));
        }
        let request = self.get(format!("{}/api/models", self.endpoint)).query(&query);
        read_json(check(send(request.timeout(API_TIMEOUT)).await?)?).await
    }

    pub async fn model_info(&self, repo_id: &str, revision: &str) -> Result<ModelInfo> {
        if !is_repo_id(repo_id) {
            return Err(Error::bad_request("That isn't a valid repo id. It should look like org/name"));
        }
        let url = format!("{}/api/models/{repo_id}/revision/{}", self.endpoint, encode(revision));
        let request = self.get(url).query(&[("blobs", "true"), ("securityStatus", "true")]).timeout(API_TIMEOUT);
        let raw: RawModel = read_json(check(send(request).await?)?).await?;

        let sha = raw.sha.ok_or_else(|| bad_gateway("Hugging Face didn't say which commit this is"))?;
        if !raw.id.split('/').all(|part| !part.is_empty() && !part.starts_with('.')) {
            return Err(bad_gateway("Hugging Face returned an unusable repo id"));
        }
        let mut files: Vec<_> = raw.siblings.into_iter().filter_map(RawFile::into_file).collect();
        files.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(ModelInfo {
            license: license(&raw.card_data),
            id: raw.id,
            sha,
            gated: if raw.gated.is_null() { Value::Bool(false) } else { raw.gated },
            pipeline_tag: raw.pipeline_tag,
            library_name: raw.library_name,
            downloads: raw.downloads,
            likes: raw.likes,
            security: security(&raw.security_repo_status),
            files,
        })
    }

    pub async fn look_up(&self, repo_id: &str, revision: &str) -> Result<Found> {
        if !is_repo_id(repo_id) {
            return Err(Error::bad_request("That isn't a valid repo id. It should look like org/name"));
        }
        let url = format!("{}/api/models/{repo_id}/revision/{}", self.endpoint, encode(revision));
        let response = send(self.get(url).timeout(API_TIMEOUT)).await?;
        if says_not_found(&response) {
            return Ok(Found::Gone);
        }
        let model: RawModel = read_json(check(response)?).await?;
        match model.sha {
            _ if model.disabled => Ok(Found::Gone),
            Some(sha) => Ok(Found::Yes { id: model.id, sha }),
            None => Err(bad_gateway("Hugging Face didn't say which commit this is")),
        }
    }

    /// The latest commits of a branch, newest first.
    pub async fn commits(&self, repo_id: &str, revision: &str) -> Result<Vec<Commit>> {
        self.about_repo(repo_id, &format!("commits/{}?limit={COMMITS}", encode(revision))).await
    }

    pub async fn refs(&self, repo_id: &str) -> Result<Refs> {
        self.about_repo(repo_id, "refs").await
    }

    async fn about_repo<T: serde::de::DeserializeOwned>(&self, repo_id: &str, what: &str) -> Result<T> {
        if !is_repo_id(repo_id) {
            return Err(Error::bad_request("That isn't a valid repo id. It should look like org/name"));
        }
        let request = self.get(format!("{}/api/models/{repo_id}/{what}", self.endpoint)).timeout(API_TIMEOUT);
        read_json(check(send(request).await?)?).await
    }

    /// Start fetching one file at an exact commit, from byte `offset` on.
    pub async fn open_file(
        &self,
        repo_id: &str,
        sha: &str,
        path: &str,
        offset: u64,
    ) -> Result<Response, reqwest::Error> {
        let path: Vec<String> = path.split('/').map(encode).collect();
        let url = format!("{}/{repo_id}/resolve/{}/{}", self.endpoint, encode(sha), path.join("/"));
        // Sizes and offsets must refer to the file itself, not a compressed transfer of it.
        let mut request = self.get(url).header(header::ACCEPT_ENCODING, "identity");
        if offset > 0 {
            request = request.header(header::RANGE, format!("bytes={offset}-"));
        }
        request.send().await
    }

    /// Did this response come from Hugging Face itself, rather than the CDN it redirects to?
    pub fn is_own(&self, response: &Response) -> bool {
        response.url().as_str().starts_with(&self.endpoint)
    }
}

impl RawFile {
    fn into_file(self) -> Option<RepoFile> {
        if !storage::is_safe_path(&self.rfilename) {
            tracing::warn!("ignoring a repo file with an unusable path: {:?}", self.rfilename);
            return None;
        }
        // Large files carry their SHA-256; the rest are plain git blobs.
        let checksum = match self.lfs {
            Some(lfs) => lfs.sha256.map(Checksum::Sha256),
            None => self.blob_id.map(Checksum::Git),
        };
        Some(RepoFile { path: self.rfilename, size: self.size.unwrap_or(0), checksum })
    }
}

fn encode(part: &str) -> String {
    utf8_percent_encode(part, URL_PART).to_string()
}

/// "name" or "org/name", with the characters Hugging Face allows.
fn is_repo_id(id: &str) -> bool {
    id.split('/').count() <= 2
        && !id.contains("..")
        && id.split('/').all(|part| {
            !part.is_empty()
                && part.len() <= 96
                && !part.starts_with(['.', '-'])
                && part.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
        })
}

fn license(card: &Value) -> Option<String> {
    match card.get("license")? {
        Value::String(name) => Some(name.clone()),
        Value::Array(names) => Some(names.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", ")),
        _ => None,
    }
}

fn security(status: &Value) -> Security {
    let issues = status["filesWithIssues"].as_array().into_iter().flatten();
    Security {
        scanned: status["scansDone"].as_bool().unwrap_or(false),
        issues: issues
            .filter_map(|issue| {
                let level = issue["level"].as_str().map(str::to_owned);
                Some(SecurityIssue { path: issue["path"].as_str()?.to_owned(), level })
            })
            .collect(),
    }
}

/// Enough to recognise a token without revealing it.
pub fn token_hint(token: &str) -> String {
    let tail: Vec<char> = token.chars().rev().take(4).collect();
    format!("hf_…{}", tail.into_iter().rev().collect::<String>())
}

pub fn looks_like_token(token: &str) -> bool {
    token.starts_with("hf_")
        && token.len() >= 20
        && token.chars().all(|c| c.is_ascii_alphanumeric() || "-_".contains(c))
}

// ---------- errors ----------

pub const NO_SUCH_REVISION: &str = "This model has no such branch or revision.";
pub const GATED: &str =
    "This model is gated. Accept its terms on huggingface.co and add a Hugging Face token in Settings.";

fn bad_gateway(message: &str) -> Error {
    Error::new(StatusCode::BAD_GATEWAY, message)
}

async fn send(request: RequestBuilder) -> Result<Response> {
    request.send().await.map_err(|err| {
        tracing::warn!("Hugging Face request failed: {err:?}");
        if err.is_builder() {
            return Error::bad_request("The Hugging Face token contains characters that can't be sent");
        }
        Error::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "Can't reach Hugging Face. Check the server's internet connection. Models on your shelf still work.",
        )
    })
}

async fn read_json<T: serde::de::DeserializeOwned>(response: Response) -> Result<T> {
    response.json().await.map_err(|err| {
        tracing::warn!("unreadable answer from Hugging Face: {err:?}");
        bad_gateway("Hugging Face sent an answer Hoard couldn't read")
    })
}

fn check(response: Response) -> Result<Response> {
    if response.status().is_success() { Ok(response) } else { Err(response_error(&response)) }
}

/// Hugging Face itself says it has no such repo. A proxy or a hotel login page in between may answer
/// 401 or 404 too, but without its headers.
fn says_not_found(response: &Response) -> bool {
    let headers = response.headers();
    headers.get("x-error-code").is_some_and(|code| code == "RepoNotFound")
        || !headers.contains_key("x-error-code")
            && headers.contains_key("x-error-message")
            && response_error(response).status == StatusCode::NOT_FOUND
}

/// Turn an error response into something a person can act on.
pub fn response_error(response: &Response) -> Error {
    let status = StatusCode::from_u16(response.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let header = |name: &str| response.headers().get(name).and_then(|v| v.to_str().ok()).unwrap_or("");
    let not_found = "Model not found (or it is private and no Hugging Face token with access is set).";
    match (header("x-error-code"), status.as_u16()) {
        ("GatedRepo", _) => Error::new(status, GATED),
        ("RevisionNotFound", _) => Error::new(status, NO_SUCH_REVISION),
        ("EntryNotFound", _) => Error::new(status, "This file is no longer in the repo."),
        (_, 401) if header("x-error-message").contains("credentials") => {
            Error::new(status, "Hugging Face rejected the saved token. Replace or remove it in Settings.")
        }
        // Hugging Face answers 401 for repos that don't exist, so as not to reveal private ones.
        ("RepoNotFound", _) | (_, 401 | 404) => Error::not_found(not_found),
        (_, 429) => {
            Error::new(status, "Hugging Face is limiting requests from this address. Try again in a few minutes.")
        }
        (_, 500..) => {
            Error::new(status, format!("Hugging Face is having problems right now ({status}). Try again later."))
        }
        _ => {
            let message = header("x-error-message");
            let message = if message.is_empty() { status.to_string() } else { message.to_owned() };
            // A redirect or other surprise isn't a meaningful status for our own answer.
            let status = if status.is_client_error() { status } else { StatusCode::BAD_GATEWAY };
            Error::new(status, format!("Hugging Face refused the request: {message}"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repo_ids() {
        for good in ["gpt2", "Qwen/Qwen2.5-7B-Instruct", "a_b/c.d-e"] {
            assert!(is_repo_id(good), "{good}");
        }
        for bad in ["", "/", "a/", "a/b/c", "../x", "a/..", "a b/c", "a/b?x=1", ".a/b"] {
            assert!(!is_repo_id(bad), "{bad}");
        }
    }

    #[test]
    fn tokens() {
        assert!(looks_like_token("hf_abcdefghijklmnopqrst"));
        assert!(!looks_like_token("hf_short"));
        assert!(!looks_like_token("hf_abcdefghijk\nlmnopqrst"));
        assert_eq!(token_hint("hf_abcdefgh1234"), "hf_…1234");
    }
}
