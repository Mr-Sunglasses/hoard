//! Hoard: a small self-hosted web app to download and keep Hugging Face models on a NAS.

use std::sync::Arc;

use tokio_util::sync::CancellationToken;

pub mod checksum;
pub mod claims;
pub mod config;
pub mod demand;
pub mod download;
pub mod error;
pub mod guard;
pub mod hub;
pub mod jobs;
pub mod mirror;
pub mod notify;
pub mod routes;
pub mod routine;
pub mod selection;
pub mod storage;
pub mod upstream;
pub mod verify;
pub mod versions;

pub struct App {
    pub config: Arc<config::Config>,
    pub hub: Arc<hub::Hub>,
    pub shelf: Arc<storage::Shelf>,
    pub claims: claims::Claims,
    pub checks: Arc<verify::Checks>,
    pub jobs: Arc<jobs::Jobs>,
    pub upstream: Arc<upstream::Upstream>,
    pub notifier: Arc<notify::Notifier>,
    pub catalog: demand::Catalog,
    pub lockout: guard::Lockout,
}

impl App {
    pub fn new(config: config::Config) -> Arc<Self> {
        let closing = CancellationToken::new();
        let config = Arc::new(config);
        let hub = Arc::new(hub::Hub::new(&config));
        let shelf = Arc::new(storage::Shelf::new(&config));
        let claims = claims::Claims::default();
        let checks = Arc::new(verify::Checks::new(hub.clone(), closing.clone()));
        let upstream = Arc::new(upstream::Upstream::new(config.clone(), hub.clone(), shelf.clone(), closing.clone()));
        let notifier = Arc::new(notify::Notifier::new(&config));
        let jobs = jobs::Jobs::new(
            config.clone(),
            hub.clone(),
            shelf.clone(),
            checks.clone(),
            claims.clone(),
            notifier.clone(),
            closing,
        );
        Arc::new(Self {
            config,
            hub,
            shelf,
            claims,
            checks,
            jobs: Arc::new(jobs),
            upstream,
            notifier,
            catalog: Default::default(),
            lockout: Default::default(),
        })
    }
}
