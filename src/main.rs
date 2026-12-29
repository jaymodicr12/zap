mod cli;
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
    net::SocketAddr,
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
use tokio_rustls::{
    TlsAcceptor,
    rustls::{
        ServerConfig,
        pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject},
    },
};
use tracing::{debug, error, info, warn};
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> std::process::ExitCode {
    match run().await {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("ZAP: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let (config_path, check) = match cli::parse(env::args_os().skip(1)) {
        Ok(cli::Command::Help) => {
            println!("{}", cli::HELP);
            return Ok(());
        }
        Ok(cli::Command::Version) => {
            println!("zap-server {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        Ok(cli::Command::Serve(path)) => (path, false),
        Ok(cli::Command::Check(path)) => (path, true),
        Err(error) => {
            eprintln!("{error}\n\n{}", cli::HELP);
            std::process::exit(2);
        }
    };
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .init();
    let config = Config::load(&config_path)?;
    let mut tls = config.tls.as_ref().map(load_tls).transpose()?;
    if check {
        println!("Configuration valid: {}", config_path.display());
        return Ok(());
    }
    let tls_files = config.tls.clone();
    let mut signals = Signals::new()?;
    let header_timeout = Duration::from_secs(config.header_timeout_seconds);
    let drain_timeout = Duration::from_secs(config.request_timeout_seconds);
    let listener = TcpListener::bind(config.listen).await?;
    let permits = Arc::new(Semaphore::new(config.max_connections));
    let pool = match &config.php_pool {
        Some(settings) => Some(php_pool::Pool::start(settings).await?),
        None => None,
    };
    info!(listen = %listener.local_addr()?, https = tls.is_some(), sites = config.sites.len(), php_backend = ?config.php_backend, php_workers = config.php_pool.as_ref().map_or(0, |p| p.workers), php_max_workers = config.php_pool.as_ref().map_or(0, |p| p.worker_limit()), "ZAP Web Server started");
    let app = App::new(config, pool);
    let (shutdown, stop) = watch::channel(false);
    let mut connections = JoinSet::new();
    loop {
        let (stream, remote_addr) = tokio::select! {
            event = signals.next() => {
                if !event? {
                    break;
                }
                if let Some(files) = &tls_files {
                    match load_tls(files) {
                        Ok(acceptor) => {
                            tls = Some(acceptor);
                            info!("TLS certificate reloaded");
                        }
                        Err(error) => error!(%error, "TLS reload failed, retaining previous certificate"),
                    }
                }
                continue;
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

struct Signals {
    #[cfg(unix)]
    terminate: tokio::signal::unix::Signal,
    #[cfg(unix)]
    reload: tokio::signal::unix::Signal,
}

impl Signals {
    fn new() -> std::io::Result<Self> {
        #[cfg(unix)]
        use tokio::signal::unix::{SignalKind, signal};
        Ok(Self {
            #[cfg(unix)]
            terminate: signal(SignalKind::terminate())?,
            #[cfg(unix)]
            reload: signal(SignalKind::hangup())?,
        })
    }

    // A hangup reloads the certificate. All other signals drain the server.
    async fn next(&mut self) -> std::io::Result<bool> {
        #[cfg(unix)]
        tokio::select! {
            result = tokio::signal::ctrl_c() => result.map(|_| false),
            _ = self.terminate.recv() => Ok(false),
            _ = self.reload.recv() => Ok(true),
        }
        #[cfg(not(unix))]
        tokio::signal::ctrl_c().await.map(|_| false)
    }
}

fn load_tls(tls: &config::Tls) -> Result<TlsAcceptor, Box<dyn std::error::Error>> {
    let chain = CertificateDer::pem_file_iter(&tls.certificate)?.collect::<Result<Vec<_>, _>>()?;
    let key = PrivateKeyDer::from_pem_file(&tls.private_key)?;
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
            let host = request
                .headers()
                .get(http::header::HOST)
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default()
                .to_owned();
            let response = app.handle(request, remote_addr).await;
            info!(target: "zap_access", %remote_addr, method = %method, host, path, status = %response.status(), elapsed_ms = started.elapsed().as_millis(), "request complete");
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
        warn!(%remote_addr, %error, "connection failed");
    }
}
