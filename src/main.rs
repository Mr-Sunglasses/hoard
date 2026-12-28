use std::{
    io::{IsTerminal, Read, Write},
    net::{SocketAddr, TcpStream},
    process::ExitCode,
    time::Duration,
};

use hoard::{App, config::Config, routes};
use tokio::signal::unix::{SignalKind, signal};

#[tokio::main]
async fn main() -> ExitCode {
    if std::env::args().nth(1).as_deref() == Some("healthcheck") {
        return if healthy(&Config::from_env().listen) { ExitCode::SUCCESS } else { ExitCode::FAILURE };
    }
    // Colors only where someone can see them, not in `docker logs`.
    tracing_subscriber::fmt().with_target(false).with_ansi(std::io::stdout().is_terminal()).init();
    let config = Config::from_env();

    let listener = match tokio::net::TcpListener::bind(&config.listen).await {
        Ok(listener) => listener,
        Err(err) => {
            tracing::error!("can't listen on {}: {err}", config.listen);
            return ExitCode::FAILURE;
        }
    };
    tracing::info!("Hoard {} on {}", env!("CARGO_PKG_VERSION"), config.listen);
    if config.app_password.is_none() {
        tracing::warn!("APP_PASSWORD is not set: anyone who can reach this server can use Hoard.");
    }

    let app = App::new(config);
    for problem in app.shelf.setup_problems() {
        tracing::error!("{problem}");
    }
    app.jobs.restore().await;
    tokio::spawn(app.upstream.clone().watch());

    let service = routes::router(app.clone()).into_make_service_with_connect_info::<SocketAddr>();
    tokio::select! {
        result = async { axum::serve(listener, service).await } => if let Err(err) = result {
            tracing::error!("{err}");
            return ExitCode::FAILURE;
        },
        () = stop_signal() => {
            app.jobs.shut_down().await;
            tracing::info!("Stopped cleanly. Unfinished downloads continue after the next start.");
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
