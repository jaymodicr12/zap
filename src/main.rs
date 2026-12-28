mod config;
mod fastcgi;
mod php_pool;
mod routing;
mod static_files;

use crate::{config::Config, routing::App};
use hyper::{server::conn::http1, service::service_fn};
use hyper_util::rt::{TokioIo, TokioTimer};
use std::{
    env,
    fs::File,
    io::BufReader,
    net::SocketAddr,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::TcpListener,
    sync::{Semaphore, watch},
    task::JoinSet,
    time::timeout,
};
use tokio_rustls::{TlsAcceptor, rustls::ServerConfig};
use tracing::{debug, error, info, warn};
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .init();
    let config_path = env::args()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("zap.toml"));
    let config = Config::load(&config_path)?;
    let tls = config.tls.as_ref().map(load_tls).transpose()?;
    let header_timeout = Duration::from_secs(config.header_timeout_seconds);
    let drain_timeout = Duration::from_secs(config.request_timeout_seconds);
    let listener = TcpListener::bind(config.listen).await?;
    let permits = Arc::new(Semaphore::new(config.max_connections));
    let pool = match &config.php_pool {
        Some(settings) => Some(php_pool::Pool::start(settings).await?),
        None => None,
    };
    info!(listen = %listener.local_addr()?, https = tls.is_some(), document_root = %config.document_root.display(), php_backend = ?config.php_backend, php_workers = config.php_pool.as_ref().map_or(0, |p| p.workers), "ZAP Web Server started");
    let app = App::new(config, pool);
    let (shutdown, stop) = watch::channel(false);
    let mut connections = JoinSet::new();
    let signal = tokio::signal::ctrl_c();
    tokio::pin!(signal);
    loop {
        let (stream, remote_addr) = tokio::select! {
            result = &mut signal => {
                result?;
                break;
            }
            Some(result) = connections.join_next() => {
                if let Err(error) = result {
                    error!(%error, "connection task failed");
                }
                continue;
            }
            accepted = listener.accept() => accepted?,
        };
        let Ok(permit) = permits.clone().try_acquire_owned() else {
            warn!(%remote_addr, "connection limit reached; dropping connection");
            continue;
        };
        let app = app.clone();
        let tls = tls.clone();
        let stop = stop.clone();
        connections.spawn(async move {
            let _permit = permit;
            if let Some(acceptor) = tls {
                match timeout(header_timeout, acceptor.accept(stream)).await {
                    Ok(Ok(stream)) => serve(stream, app, remote_addr, header_timeout, stop).await,
                    Ok(Err(error)) => debug!(%remote_addr, %error, "TLS handshake failed"),
                    Err(_) => debug!(%remote_addr, "TLS handshake timed out"),
                }
            } else {
                serve(stream, app, remote_addr, header_timeout, stop).await;
            }
        });
    }
    drop(listener);
    shutdown.send_replace(true);
    if timeout(drain_timeout, async {
        while connections.join_next().await.is_some() {}
    })
    .await
    .is_err()
    {
        warn!("shutdown deadline reached");
        connections.shutdown().await;
    }
    app.shutdown().await;
    Ok(())
}

fn load_tls(tls: &config::Tls) -> Result<TlsAcceptor, Box<dyn std::error::Error>> {
    let mut certs = BufReader::new(File::open(&tls.certificate)?);
    let chain = rustls_pemfile::certs(&mut certs).collect::<Result<Vec<_>, _>>()?;
    let mut keys = BufReader::new(File::open(&tls.private_key)?);
    let key = rustls_pemfile::private_key(&mut keys)?.ok_or("missing PEM private key")?;
    // Keep Windows builds independent of CMake. Ring supports classical TLS 1.2/1.3.
    #[allow(deprecated)]
    let provider = tokio_rustls::rustls::crypto::ring::default_provider();
    let mut server = ServerConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_single_cert(chain, key)?;
    server.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(TlsAcceptor::from(Arc::new(server)))
}

async fn serve(
    stream: impl AsyncRead + AsyncWrite + Unpin,
    app: App,
    remote_addr: SocketAddr,
    header_timeout: Duration,
    mut stop: watch::Receiver<bool>,
) {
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
    let connection = http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(header_timeout)
        .serve_connection(TokioIo::new(stream), service);
    tokio::pin!(connection);
    let result = tokio::select! {
        result = &mut connection => result,
        _ = stop.changed() => {
            connection.as_mut().graceful_shutdown();
            connection.await
        }
    };
    if let Err(error) = result {
        debug!(%remote_addr, %error, "connection failed");
    }
}
