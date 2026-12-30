//! What Hoard does without being asked: once per CHECK_EVERY_HOURS it looks for news about the
//! models on the shelf, updates those that are set to update by themselves, and tells about the rest.

use std::sync::Arc;

use crate::{
    App,
    error::{Error, Result, blocking},
    jobs::{self, JobView},
    storage::{self, Meta},
};

/// Longer lists are cut in messages.
const NAMES: usize = 5;

impl App {
    /// Runs until the server stops.
    pub async fn watch(self: Arc<Self>) {
        let app = self.clone();
        let upstream = self.upstream.clone();
        upstream
            .watch(move || {
                let app = app.clone();
                Box::pin(async move { app.act_on_news().await })
            })
            .await;
    }

    pub async fn act_on_news(self: &Arc<Self>) {
        let shelf = self.shelf.clone();
        let models = blocking(move || {
            let name = |dir: &std::path::Path| dir.file_name().unwrap_or_default().to_string_lossy().into_owned();
            Ok(shelf.folders().iter().filter_map(|dir| Some((name(dir), storage::read_meta(dir)?))).collect::<Vec<_>>())
        });
        let Ok(models) = models.await else { return };

        let (mut updates, mut gone) = (Vec::new(), Vec::new());
        for (folder, meta) in models {
            let news = self.upstream.news(&folder, &meta);
            if news.gone {
                gone.push(meta.repo_id.clone());
            }
            // An automatic update that broke off, say in a long outage, is taken up again.
            let broke_off = meta.incomplete && meta.auto_update && self.jobs.has_failed(&folder);
            if !broke_off && (!news.update || meta.pinned || meta.incomplete) {
                continue;
            }
            if meta.auto_update {
                tracing::info!("{}: updating by itself", meta.repo_id);
                let repo_id = meta.repo_id.clone();
                if let Err(err) = self.update(&folder, None).await {
                    tracing::warn!("{repo_id}: can't update: {}", err.message);
                    if news.fresh {
                        self.notifier.send("failed", format!("Can't update {repo_id}: {}", err.message), &[repo_id]);
                    }
                }
            } else if news.fresh {
                updates.push(meta.repo_id);
            }
        }
        self.upstream.save().await;
        if !updates.is_empty() {
            let (s, names) = (if updates.len() == 1 { "" } else { "s" }, list(&updates));
            self.notifier.send("update_available", format!("Update{s} available for {names}"), &updates);
        }
        if !gone.is_empty() {
            let message = format!("No longer on Hugging Face: {}. Your copy still works.", list(&gone));
            self.notifier.send("gone", message, &gone);
        }
    }

    /// Fetch the newest version of a model, or the missing files of an unfinished one.
    pub async fn update(self: &Arc<Self>, folder: &str, keep: Option<bool>) -> Result<JobView> {
        let meta = self.managed_meta(folder).await?;
        // Finish a pinned version as it is, rather than going on to the newest.
        let commit = meta.sha.as_deref().filter(|_| meta.pinned && meta.incomplete);
        let request = jobs::Request {
            repo_id: &meta.repo_id,
            folder: Some(folder),
            revision: if meta.revision.is_empty() { "main" } else { &meta.revision },
            include: meta.include.clone(),
            commit,
            keep,
            ..jobs::Request::default()
        };
        let job = self.jobs.start(request).await?;
        if commit.is_none() {
            self.upstream.note(&job.name, &job.repo_id, &job.revision, &job.sha).await;
        }
        Ok(job)
    }

    /// Folders copied in by hand can't be checked or updated: Hoard doesn't know where they came from.
    pub async fn managed_meta(&self, folder: &str) -> Result<Meta> {
        let (models_dir, folder) = (self.config.models_dir.clone(), folder.to_owned());
        blocking(move || {
            storage::read_meta(&storage::existing_model_dir(&models_dir, &folder)?)
                .ok_or_else(|| Error::bad_request("This folder was not downloaded by Hoard"))
        })
        .await
    }
}

fn list(names: &[String]) -> String {
    let shown = names[..names.len().min(NAMES)].join(", ");
    if names.len() > NAMES { format!("{shown} and {} more", names.len() - NAMES) } else { shown }
}
