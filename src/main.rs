mod config;
mod fastcgi;
mod routing;

use crate::{config::Config, routing::App};
use hyper::service::service_fn;
use hyper_util::{
    rt::{TokioExecutor, TokioIo},
    server::conn::auto::Builder,
};
use std::{env, path::PathBuf, sync::Arc, time::Instant};
use tokio::{net::TcpListener, sync::Semaphore};
use tracing::{error, info, warn};
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| "info,zap_server=debug".into()),
        )
        .init();
    let config_path = env::args()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("zap.toml"));
    let config = Config::load(&config_path)?;
    let listener = TcpListener::bind(config.listen).await?;
    info!(listen = %config.listen, document_root = %config.document_root.display(), php_backend = ?config.php_backend, "ZAP Web Server started");
    let app = App::new(config.clone());
    let permits = Arc::new(Semaphore::new(config.max_connections));
    loop {
        let (stream, remote_addr) = listener.accept().await?;
        let Ok(permit) = permits.clone().try_acquire_owned() else {
            warn!(%remote_addr, "connection limit reached; dropping connection");
            continue;
        };
        let app = app.clone();
        tokio::spawn(async move {
            let io = TokioIo::new(stream);
            let service = service_fn(move |request| {
                let app = app.clone();
                async move {
                    let started = Instant::now();
                    let method = request.method().clone();
                    let path = request.uri().path().to_owned();
                    let response = app.handle(request, remote_addr).await;
                    info!(%remote_addr, method = %method, path, status = %response.status(), elapsed_ms = started.elapsed().as_millis(), "request complete");
                    Ok::<_, hyper::Error>(response)
                }
            });
            if let Err(error) = Builder::new(TokioExecutor::new())
                .serve_connection_with_upgrades(io, service)
                .await
            {
                error!(%remote_addr, %error, "connection failed");
            }
            drop(permit);
        });
    }
}
