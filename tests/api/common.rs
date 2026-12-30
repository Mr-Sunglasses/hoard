//! A fake Hugging Face, and a Hoard server that talks to it.

use std::{
    collections::HashMap,
    net::SocketAddr,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Redirect, Response},
    routing::get,
};
use futures_util::stream::{self, StreamExt};
use hoard::{App, checksum::hex, config::Config, routes};
use serde_json::{Value, json};
use sha1::{Digest, Sha1};
use sha2::Sha256;
use tempfile::TempDir;

pub const REPO: &str = "org/model";
pub const FOLDER: &str = "org__model";

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Mood {
    Normal,
    /// Send this many bytes per request, then nothing more.
    StallAfter(usize),
    /// Send this many bytes per request, then cut the connection.
    DropAfter(usize),
    Corrupt,
    IgnoreRange,
    Gated,
    /// Send file requests on to another host, like the real one does for large files.
    Redirect,
    /// Everything answers 503.
    Down,
}

/// (path, content)
pub type Files = Vec<(String, Vec<u8>)>;

pub struct Fake {
    pub mood: Mood,
    pub sha: String,
    /// The model was deleted or made private.
    pub gone: bool,
    /// The model was renamed to this.
    pub new_id: Option<String>,
    pub files: Files,
    /// Earlier commits and their files, oldest first.
    pub history: Vec<(String, Files)>,
    /// (path, offset) of every file request.
    pub requests: Vec<(String, u64)>,
    /// The Authorization header of file requests: (at Hugging Face, at the CDN).
    pub tokens: (Option<String>, Option<String>),
}

type Shared = Arc<Mutex<Fake>>;

impl Fake {
    /// The commit a revision means, and its files. Anything unknown is a branch.
    fn at(&self, revision: &str) -> (&str, &[(String, Vec<u8>)]) {
        let old = self.history.iter().find(|(sha, _)| sha == revision);
        old.map_or((&self.sha, &self.files), |(sha, files)| (sha, files))
    }
}

async fn model_info(
    State(fake): State<Shared>,
    Path((org, name, revision)): Path<(String, String, String)>,
) -> Response {
    let fake = fake.lock().unwrap();
    let (sha, files) = fake.at(&revision);
    if fake.mood == Mood::Down {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    if org != "org" || fake.gone {
        // Like the real one.
        return (StatusCode::UNAUTHORIZED, [("x-error-message", "Invalid username or password.")]).into_response();
    }
    let files: Vec<_> = files
        .iter()
        .map(|(path, data)| {
            let blob = hex(&Sha1::digest([format!("blob {}\0", data.len()).as_bytes(), data].concat()));
            let mut file = json!({ "rfilename": path, "size": data.len(), "blobId": blob });
            if !path.ends_with(".json") {
                file["lfs"] = json!({ "sha256": hex(&Sha256::digest(data)), "size": data.len() });
            }
            file
        })
        .collect();
    let info = json!({ "id": fake.new_id.clone().unwrap_or(format!("{org}/{name}")), "sha": sha, "gated": fake.mood == Mood::Gated, "siblings": files,
        "cardData": { "license": ["mit", "other"] }, "pipeline_tag": "text-generation", "likes": 5,
        "securityRepoStatus": { "scansDone": true, "filesWithIssues": [{ "path": "a.bin", "level": "unsafe" }] } });
    Json(info).into_response()
}

async fn file(
    State(fake): State<Shared>,
    Path((_, _, revision, path)): Path<(String, String, String, String)>,
    headers: HeaderMap,
) -> Response {
    let mut fake = fake.lock().unwrap();
    let mood = fake.mood;
    let range = headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok()?.strip_prefix("bytes=")?.strip_suffix('-')?.parse().ok());
    fake.requests.push((path.clone(), range.unwrap_or(0) as u64));
    match mood {
        Mood::Down => return StatusCode::SERVICE_UNAVAILABLE.into_response(),
        Mood::Redirect => {
            fake.tokens.0 = authorization(&headers);
            let host = headers[header::HOST].to_str().unwrap().replace("127.0.0.1", "localhost");
            return Redirect::temporary(&format!("http://{host}/cdn/{path}")).into_response();
        }
        Mood::Gated => return (StatusCode::FORBIDDEN, [("x-error-code", "GatedRepo")]).into_response(),
        _ => {}
    }
    let Some((_, data)) = fake.at(&revision).1.iter().find(|(p, _)| *p == path) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let mut data = data.clone();
    if mood == Mood::Corrupt && !path.ends_with(".json") {
        data[0] ^= 1;
    }
    let total = data.len();
    let range: Option<usize> = range.filter(|_| mood != Mood::IgnoreRange);
    let rest = data.split_off(range.unwrap_or(0));
    let small = path.ends_with(".json");
    let body = match mood {
        Mood::StallAfter(n) if !small && n < rest.len() => Body::from_stream(
            stream::iter([Ok::<_, std::io::Error>(Bytes::copy_from_slice(&rest[..n]))]).chain(stream::pending()),
        ),
        Mood::DropAfter(n) if !small && n < rest.len() => {
            let sent = Bytes::copy_from_slice(&rest[..n]);
            // Let the data go out before the connection is cut.
            Body::from_stream(stream::iter([0, 1]).then(move |i| {
                let sent = sent.clone();
                async move {
                    if i == 0 {
                        return Ok(sent);
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    Err(std::io::Error::other("cut"))
                }
            }))
        }
        _ => Body::from(rest),
    };
    match range {
        Some(start) => {
            let content_range = format!("bytes {start}-{}/{total}", total - 1);
            (StatusCode::PARTIAL_CONTENT, [(header::CONTENT_RANGE, content_range)], body).into_response()
        }
        None => body.into_response(),
    }
}

/// Same server under another name, so to a client it's another host.
async fn cdn(State(fake): State<Shared>, Path(path): Path<String>, headers: HeaderMap) -> Response {
    let mut fake = fake.lock().unwrap();
    fake.tokens.1 = authorization(&headers);
    fake.files.iter().find(|(p, _)| *p == path).unwrap().1.clone().into_response()
}

fn authorization(headers: &HeaderMap) -> Option<String> {
    Some(headers.get(header::AUTHORIZATION)?.to_str().unwrap().to_owned())
}

async fn commits(State(fake): State<Shared>) -> Response {
    let fake = fake.lock().unwrap();
    if fake.mood == Mood::Down {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    let shas = std::iter::once(&fake.sha).chain(fake.history.iter().rev().map(|(sha, _)| sha));
    let commit =
        |sha| json!({ "id": sha, "title": format!("Commit {sha}"), "date": "2026-01-01T00:00:00.000Z", "authors": [] });
    Json(shas.map(commit).collect::<Vec<_>>()).into_response()
}

async fn refs() -> Json<Value> {
    Json(json!({ "tags": [], "converts": [], "branches": [
        { "name": "main", "ref": "refs/heads/main", "targetCommit": "x" }, { "name": "fp16", "ref": "refs/heads/fp16", "targetCommit": "y" }] }))
}

async fn whoami(State(fake): State<Shared>, headers: HeaderMap) -> Response {
    if fake.lock().unwrap().mood == Mood::Down {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    if headers.get(header::AUTHORIZATION).is_none_or(|v| v != &format!("Bearer {GOOD_TOKEN}")) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    Json(json!({ "name": "someone", "auth": { "accessToken": { "displayName": "nas", "role": "read" } } }))
        .into_response()
}

async fn search(State(_): State<Shared>) -> Json<Value> {
    Json(json!([{ "_id": "1", "id": REPO, "downloads": 3, "lastModified": "2026-01-01T00:00:00.000Z" }]))
}

pub const GOOD_TOKEN: &str = "hf_goodgoodgoodgoodgood";

pub async fn serve(router: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        axum::serve(listener, router.into_make_service_with_connect_info::<SocketAddr>()).await.unwrap()
    });
    url
}

pub struct World {
    pub fake: Shared,
    pub url: String,
    pub client: reqwest::Client,
    pub tmp: TempDir,
    config: Config,
    pub app: Arc<App>,
}

/// Deterministic data that differs per seed.
pub fn data(seed: u8, len: usize) -> Vec<u8> {
    (0..len).map(|i| (i as u32).wrapping_mul(2654435761).to_le_bytes()[3] ^ seed).collect()
}

impl World {
    pub async fn new() -> Self {
        Self::with(|_| {}).await
    }

    pub async fn with(adjust: impl FnOnce(&mut Config)) -> Self {
        let fake: Shared = Arc::new(Mutex::new(Fake {
            mood: Mood::Normal,
            sha: "c0ffee".into(),
            gone: false,
            new_id: None,
            files: vec![
                ("config.json".into(), b"{\"a\": 1}".to_vec()),
                ("model.safetensors".into(), data(1, 300_000)),
                ("onnx/model.onnx".into(), data(2, 100_000)),
            ],
            history: vec![],
            requests: vec![],
            tokens: (None, None),
        }));
        let hub = Router::new()
            .route("/api/models", get(search))
            .route("/api/models/{org}/{name}/revision/{revision}", get(model_info))
            .route("/api/models/{org}/{name}/commits/{revision}", get(commits))
            .route("/api/models/{org}/{name}/refs", get(refs))
            .route("/api/whoami-v2", get(whoami))
            .route("/cdn/{*path}", get(cdn))
            .route("/{org}/{name}/resolve/{sha}/{*path}", get(file))
            .with_state(fake.clone());

        let tmp = tempfile::tempdir().unwrap();
        let mut config = Config {
            models_dir: tmp.path().join("models"),
            config_dir: tmp.path().join("config"),
            listen: String::new(),
            app_password: None,
            env_token: None,
            hf_endpoint: serve(hub).await,
            allowed_hosts: vec![],
            trusted_proxies: vec![],
            max_parallel_downloads: 2,
            min_free_bytes: 0,
            keep_versions: None,
            check_every: Duration::ZERO,
            fetch_missing: false,
            max_speed: None,
            notify_url: None,
            retry_delay: Duration::from_millis(5),
        };
        adjust(&mut config);
        std::fs::create_dir_all(&config.models_dir).unwrap();
        let app = App::new(config.clone());
        let url = serve(routes::router(app.clone())).await;
        Self { fake, url, client: reqwest::Client::new(), tmp, config, app }
    }

    /// Like `docker stop`.
    pub async fn stop(&self) {
        self.app.jobs.shut_down().await;
    }

    /// Like `docker start` after a stop.
    pub async fn start_again(&mut self) {
        self.app = App::new(self.config.clone());
        self.app.jobs.restore().await;
        self.url = serve(routes::router(self.app.clone())).await;
    }

    pub fn mood(&self, mood: Mood) {
        self.fake.lock().unwrap().mood = mood;
    }

    /// The repo's next commit.
    pub fn publish(&self, sha: &str, change: impl FnOnce(&mut Files)) {
        let mut fake = self.fake.lock().unwrap();
        let before = (std::mem::replace(&mut fake.sha, sha.into()), fake.files.clone());
        if before.0 != sha {
            fake.history.push(before);
        }
        change(&mut fake.files);
    }

    pub async fn update(&self) -> Value {
        let (status, job) = self.call("POST", &format!("/api/library/{FOLDER}/update"), None).await;
        assert_eq!(status, 200, "{job}");
        self.finished().await
    }

    pub fn requests(&self) -> Vec<(String, u64)> {
        std::mem::take(&mut self.fake.lock().unwrap().requests)
    }

    pub fn models(&self) -> PathBuf {
        self.tmp.path().join("models")
    }

    pub fn model(&self) -> PathBuf {
        self.models().join(FOLDER)
    }

    pub fn meta(&self) -> Value {
        serde_json::from_slice(&std::fs::read(self.model().join(".hoard.json")).unwrap()).unwrap()
    }

    /// The file on disk is exactly what the repo holds.
    pub fn assert_intact(&self, path: &str) {
        let fake = self.fake.lock().unwrap();
        let expected = &fake.files.iter().find(|(p, _)| p == path).unwrap().1;
        assert!(std::fs::read(self.model().join(path)).unwrap() == *expected, "{path} differs");
    }

    pub async fn call(&self, method: &str, path: &str, body: Option<Value>) -> (u16, Value) {
        let mut request = self
            .client
            .request(method.parse().unwrap(), format!("{}{path}", self.url))
            .header("X-Requested-With", "hoard");
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request.send().await.unwrap();
        (response.status().as_u16(), response.json().await.unwrap())
    }

    pub async fn get(&self, path: &str) -> Value {
        let (status, body) = self.call("GET", path, None).await;
        assert_eq!(status, 200, "{body}");
        body
    }

    pub async fn download(&self, include: Value) -> Value {
        let (status, job) =
            self.call("POST", "/api/downloads", Some(json!({ "repo_id": REPO, "include": include }))).await;
        assert_eq!(status, 200, "{job}");
        job
    }

    /// Wait until the newest job satisfies a condition.
    pub async fn job_when(&self, what: &str, condition: impl Fn(&Value) -> bool) -> Value {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let job = self.get("/api/downloads").await[0].clone();
            if condition(&job) {
                return job;
            }
            assert!(Instant::now() < deadline, "never {what}: {job}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    pub async fn finished(&self) -> Value {
        self.job_when("finished", |j| ["done", "error", "cancelled"].contains(&j["status"].as_str().unwrap())).await
    }

    pub async fn shelf(&self) -> HashMap<String, Value> {
        let library = self.get("/api/library?refresh=true").await;
        let models = library["models"].as_array().unwrap();
        models.iter().map(|m| (m["name"].as_str().unwrap().to_owned(), m.clone())).collect()
    }
}
