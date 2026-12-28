//! What Hugging Face says about the models on the shelf: is there an update, was it renamed, is it
//! still there at all?
//!
//! Asked once a day (CHECK_EVERY_HOURS) and whenever someone presses the button. The answers are
//! kept in CONFIG_DIR/upstream.json.

use std::{
    collections::BTreeMap,
    fs,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::{
    config::Config,
    error::{Error, Result, blocking},
    hub::{Found, Hub},
    storage::{self, Meta, Shelf},
};

/// Waits, in units of `Config::retry_delay` (seconds).
const AFTER_START: u32 = 60;
const AFTER_FAILURE: u32 = 3600;
const BETWEEN_MODELS: u32 = 1;

/// The last answer about one model.
#[derive(Clone, Serialize, Deserialize)]
struct Answer {
    /// Asked about this repo. If the folder follows something else now, the answer is void.
    repo_id: String,
    /// ... and this branch.
    revision: String,
    checked_at: DateTime<Utc>,
    /// When Hugging Face first said it doesn't have the model.
    gone_since: Option<DateTime<Utc>>,
    /// Its new id, if it was renamed.
    moved_to: Option<String>,
    /// The newest commit of the branch. Stays known after the model is gone.
    latest_sha: Option<String>,
}

impl Answer {
    fn is_about(&self, repo_id: &str, revision: &str) -> bool {
        self.repo_id == repo_id && self.revision == revision
    }

    fn view(&self, local_sha: Option<&str>) -> Value {
        let update = self.gone_since.is_none() && self.latest_sha.is_some() && self.latest_sha.as_deref() != local_sha;
        json!({
            "checked_at": self.checked_at,
            "gone_since": self.gone_since,
            "moved_to": self.moved_to,
            "latest_sha": self.latest_sha,
            "local_sha": local_sha,
            "update_available": update,
        })
    }
}

#[derive(Default, Serialize, Deserialize)]
struct Answers {
    /// When all models were last checked.
    all_checked_at: Option<DateTime<Utc>>,
    /// By folder name.
    models: BTreeMap<String, Answer>,
}

pub struct Upstream {
    config: Arc<Config>,
    hub: Arc<Hub>,
    shelf: Arc<Shelf>,
    file: PathBuf,
    answers: Mutex<Answers>,
    closing: CancellationToken,
}

impl Upstream {
    pub fn new(config: Arc<Config>, hub: Arc<Hub>, shelf: Arc<Shelf>, closing: CancellationToken) -> Self {
        let file = config.config_dir.join("upstream.json");
        // Without it, everything is simply asked again.
        let answers = fs::read(&file).ok().and_then(|json| serde_json::from_slice(&json).ok()).unwrap_or_default();
        Self { config, hub, shelf, file, answers: Mutex::new(answers), closing }
    }

    /// What's known about a model, for the library.
    pub fn view(&self, folder: &str, repo_id: &str, revision: &str, local_sha: Option<&str>) -> Option<Value> {
        let answers = self.answers.lock().unwrap();
        answers.models.get(folder).filter(|a| a.is_about(repo_id, revision)).map(|a| a.view(local_sha))
    }

    /// Ask Hugging Face about one model.
    pub async fn check(self: &Arc<Self>, folder: &str, meta: &Meta) -> Result<Value> {
        let answer = self.ask(folder, meta).await?;
        self.save().await;
        Ok(answer.view(meta.sha.as_deref()))
    }

    /// A download just asked for the newest commit, so there's no need to ask again.
    pub async fn note(self: &Arc<Self>, folder: &str, repo_id: &str, revision: &str, sha: &str) {
        let answer = Answer {
            repo_id: repo_id.to_owned(),
            revision: revision.to_owned(),
            checked_at: Utc::now(),
            gone_since: None,
            moved_to: None,
            latest_sha: Some(sha.to_owned()),
        };
        self.answers.lock().unwrap().models.insert(folder.to_owned(), answer);
        self.save().await;
    }

    pub fn forget(&self, folder: &str) {
        self.answers.lock().unwrap().models.remove(folder);
    }

    async fn ask(&self, folder: &str, meta: &Meta) -> Result<Answer> {
        let branch = if meta.revision.is_empty() { "main" } else { &meta.revision };
        let found = self.hub.look_up(&meta.repo_id, branch).await?;
        let now = Utc::now();
        let mut answers = self.answers.lock().unwrap();
        let before = answers.models.get(folder).filter(|a| a.is_about(&meta.repo_id, &meta.revision));
        let answer = match found {
            Found::Yes { id, sha } => Answer {
                repo_id: meta.repo_id.clone(),
                revision: meta.revision.clone(),
                checked_at: now,
                gone_since: None,
                moved_to: (id != meta.repo_id).then_some(id),
                latest_sha: Some(sha),
            },
            Found::Gone => {
                let gone_since = before.and_then(|a| a.gone_since);
                if gone_since.is_none() {
                    tracing::warn!("{} is no longer on Hugging Face (or is private now)", meta.repo_id);
                }
                Answer {
                    repo_id: meta.repo_id.clone(),
                    revision: meta.revision.clone(),
                    checked_at: now,
                    gone_since: gone_since.or(Some(now)),
                    moved_to: before.and_then(|a| a.moved_to.clone()),
                    latest_sha: before.and_then(|a| a.latest_sha.clone()),
                }
            }
        };
        answers.models.insert(folder.to_owned(), answer.clone());
        Ok(answer)
    }

    /// Ask about every model. Stops at the first sign that Hugging Face can't be asked right now.
    pub async fn check_all(self: &Arc<Self>) -> Result<()> {
        let shelf = self.shelf.clone();
        let models: Vec<(String, Meta)> = blocking(move || {
            let name = |dir: &PathBuf| dir.file_name().unwrap_or_default().to_string_lossy().into_owned();
            Ok(shelf.folders().iter().filter_map(|dir| Some((name(dir), storage::read_meta(dir)?))).collect())
        })
        .await?;
        // An empty shelf may just be a disk that isn't mounted.
        if !models.is_empty() {
            self.answers.lock().unwrap().models.retain(|folder, _| models.iter().any(|(name, _)| name == folder));
        }

        let mut result = Ok(());
        for (folder, meta) in &models {
            match self.ask(folder, meta).await {
                Err(err) if err.status.is_server_error() || err.status.as_u16() == 429 => {
                    result = Err(err);
                    break;
                }
                Err(err) => tracing::warn!("can't check {}: {}", meta.repo_id, err.message),
                Ok(_) => {}
            }
            if !self.sleep(self.config.retry_delay * BETWEEN_MODELS).await {
                result = Err(Error::internal("Hoard is stopping"));
                break;
            }
        }
        if result.is_ok() {
            self.answers.lock().unwrap().all_checked_at = Some(Utc::now());
        }
        self.save().await;
        result
    }

    /// Keep checking, once per CHECK_EVERY_HOURS, until the server stops.
    pub async fn watch(self: Arc<Self>) {
        let every = self.config.check_every;
        if every.is_zero() {
            return;
        }
        let mut pause = self.config.retry_delay * AFTER_START;
        loop {
            let last = self.answers.lock().unwrap().all_checked_at;
            let age = last.and_then(|at| (Utc::now() - at).to_std().ok()).unwrap_or(every);
            if !self.sleep(every.saturating_sub(age).max(pause)).await {
                return;
            }
            if let Err(err) = self.check_all().await
                && !self.closing.is_cancelled()
            {
                tracing::info!("Couldn't ask Hugging Face about the models on the shelf: {}", err.message);
                pause = self.config.retry_delay * AFTER_FAILURE;
            }
        }
    }

    /// False if the server is stopping.
    async fn sleep(&self, time: Duration) -> bool {
        tokio::select! {
            () = tokio::time::sleep(time) => true,
            () = self.closing.cancelled() => false,
        }
    }

    async fn save(self: &Arc<Self>) {
        let this = self.clone();
        let written = tokio::task::spawn_blocking(move || {
            let answers = this.answers.lock().unwrap();
            let json = serde_json::to_vec(&*answers)?;
            fs::create_dir_all(&this.config.config_dir)?;
            storage::write_atomic(&this.file, &json, 0o600)
        });
        if let Ok(Err(err)) = written.await {
            tracing::error!("Couldn't save {}: {err}", self.file.display());
        }
    }
}
