//! Hoard: a small self-hosted web app to download and keep Hugging Face models on a NAS.

use std::sync::Arc;

pub mod checksum;
pub mod config;
pub mod download;
pub mod error;
pub mod guard;
pub mod hub;
pub mod jobs;
pub mod routes;
pub mod selection;
pub mod storage;

pub struct App {
    pub config: Arc<config::Config>,
    pub hub: Arc<hub::Hub>,
    pub jobs: jobs::Jobs,
}

impl App {
    pub fn new(config: config::Config) -> Arc<Self> {
        let config = Arc::new(config);
        let hub = Arc::new(hub::Hub::new(&config));
        let jobs = jobs::Jobs::new(config.clone(), hub.clone());
        Arc::new(Self { config, hub, jobs })
    }
}
