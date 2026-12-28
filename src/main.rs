use std::{
    io::{Read, Write},
    net::{SocketAddr, TcpStream},
    process::ExitCode,
    time::Duration,
};

use hoard::{App, config::Config, routes};
use tokio::signal::unix::{SignalKind, signal};

#[tokio::main]
async fn main() -> ExitCode {
    let config = Config::from_env();
    if std::env::args().nth(1).as_deref() == Some("healthcheck") {
        return if healthy(&config.listen) { ExitCode::SUCCESS } else { ExitCode::FAILURE };
    }
    tracing_subscriber::fmt().with_target(false).init();

    let listener = match tokio::net::TcpListener::bind(&config.listen).await {
        Ok(listener) => listener,
        Err(err) => {
            tracing::error!("can't listen on {}: {err}", config.listen);
            return ExitCode::FAILURE;
        }
    };
    tracing::info!(
        "Hoard {} on {}, models in {}",
        env!("CARGO_PKG_VERSION"),
        config.listen,
        config.models_dir.display()
    );
    if config.app_password.is_none() {
        tracing::warn!("APP_PASSWORD isn't set: anyone on this network can use Hoard");
    }

    let app = App::new(config);
    let server = axum::serve(listener, routes::router(app.clone()));
    tokio::select! {
        result = server => if let Err(err) = result {
            tracing::error!("{err}");
            return ExitCode::FAILURE;
        },
        () = stop_signal() => {
            tracing::info!("stopping");
            app.jobs.shut_down().await;
        }
    }
    ExitCode::SUCCESS
}

async fn stop_signal() {
    let mut terminate = signal(SignalKind::terminate()).expect("SIGTERM can be handled");
    tokio::select! {
        _ = terminate.recv() => {}
        _ = tokio::signal::ctrl_c() => {}
    }
}

/// `hoard healthcheck`: the Docker image has no shell or curl, so the binary asks itself.
fn healthy(listen: &str) -> bool {
    let port = listen.rsplit(':').next().and_then(|p| p.parse().ok()).unwrap_or(8080);
    let ask = || -> std::io::Result<bool> {
        let address = SocketAddr::from(([127, 0, 0, 1], port));
        let mut stream = TcpStream::connect_timeout(&address, Duration::from_secs(3))?;
        stream.set_read_timeout(Some(Duration::from_secs(3)))?;
        stream.write_all(b"GET /healthz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")?;
        let mut answer = String::new();
        stream.read_to_string(&mut answer)?;
        Ok(answer.starts_with("HTTP/1.1 200"))
    };
    ask().unwrap_or(false)
}
