use serde::Deserialize;
use std::{
    fs,
    net::SocketAddr,
    path::{Path, PathBuf},
};
use thiserror::Error;

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub tls: Option<Tls>,
    pub header_timeout_seconds: u64,
    pub listen: SocketAddr,
    pub document_root: PathBuf,
    pub php_backend: Option<SocketAddr>,
    pub php_pool: Option<PhpPool>,
    pub max_request_bytes: usize,
    pub max_response_bytes: usize,
    pub request_timeout_seconds: u64,
    pub max_connections: usize,
    pub wordpress_rewrite: bool,
    pub index_files: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PhpPool {
    pub executable: PathBuf,
    #[serde(default = "default_workers")]
    pub workers: usize,
    #[serde(default = "default_max_requests")]
    pub max_requests: usize,
}

fn default_workers() -> usize {
    2
}

fn default_max_requests() -> usize {
    500
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tls {
    pub certificate: PathBuf,
    pub private_key: PathBuf,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            tls: None,
            header_timeout_seconds: 10,
            listen: "127.0.0.1:8080".parse().expect("valid default address"),
            document_root: PathBuf::from("./www"),
            php_backend: None,
            php_pool: None,
            max_request_bytes: 8 * 1024 * 1024,
            max_response_bytes: 32 * 1024 * 1024,
            request_timeout_seconds: 30,
            max_connections: 128,
            wordpress_rewrite: true,
            index_files: vec!["index.php".into(), "index.html".into()],
        }
    }
}

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("could not read configuration {path}: {source}")]
    Read {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("invalid TOML in {path}: {source}")]
    Parse {
        path: PathBuf,
        source: Box<toml::de::Error>,
    },
    #[error("document_root does not exist or cannot be resolved ({path}): {source}")]
    DocumentRoot {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("max_connections must be positive and within the semaphore limit")]
    NoConnections,
    #[error("max_request_bytes and max_response_bytes must be greater than zero")]
    NoBodyLimit,
    #[error("request and header timeouts must be between 1 and 86400 seconds")]
    NoTimeout,
    #[error("index_files must contain only simple file names")]
    InvalidIndex,
    #[error("document_root must be a directory")]
    NotDirectory,
    #[error("TLS private key must be outside the document root")]
    KeyInsideRoot,
    #[error("cannot resolve TLS key: {0}")]
    KeyPath(std::io::Error),
    #[error("choose either php_backend or [php_pool]")]
    ConflictingPhp,
    #[error("php_pool requires 1 to 64 workers and a positive max_requests")]
    InvalidPool,
    #[error("cannot resolve php_pool.executable: {0}")]
    PhpExecutable(std::io::Error),
}

impl Config {
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let text = fs::read_to_string(path).map_err(|source| ConfigError::Read {
            path: path.into(),
            source,
        })?;
        let mut config: Self = toml::from_str(&text).map_err(|source| ConfigError::Parse {
            path: path.into(),
            source: Box::new(source),
        })?;
        let base = path.parent().unwrap_or_else(|| Path::new("."));
        if let Some(pool) = &mut config.php_pool {
            if !(1..=64).contains(&pool.workers) || pool.max_requests == 0 {
                return Err(ConfigError::InvalidPool);
            }
            if config.php_backend.is_some() {
                return Err(ConfigError::ConflictingPhp);
            }
            pool.executable = base
                .join(&pool.executable)
                .canonicalize()
                .map_err(ConfigError::PhpExecutable)?;
        } else if config.php_backend.is_none() {
            config.php_backend = Some(([127, 0, 0, 1], 9000).into());
        }
        config.document_root = base.join(&config.document_root);
        if let Some(tls) = &mut config.tls {
            tls.certificate = base.join(&tls.certificate);
            tls.private_key = base.join(&tls.private_key);
        }
        config.document_root =
            config
                .document_root
                .canonicalize()
                .map_err(|source| ConfigError::DocumentRoot {
                    path: config.document_root.clone(),
                    source,
                })?;
        if config.max_connections == 0
            || config.max_connections > tokio::sync::Semaphore::MAX_PERMITS
        {
            return Err(ConfigError::NoConnections);
        }
        if config.max_request_bytes == 0 || config.max_response_bytes == 0 {
            return Err(ConfigError::NoBodyLimit);
        }
        if !(1..=86400).contains(&config.request_timeout_seconds)
            || !(1..=86400).contains(&config.header_timeout_seconds)
        {
            return Err(ConfigError::NoTimeout);
        }
        if !config.document_root.is_dir() {
            return Err(ConfigError::NotDirectory);
        }
        if let Some(tls) = &config.tls
            && tls
                .private_key
                .canonicalize()
                .map_err(ConfigError::KeyPath)?
                .starts_with(&config.document_root)
        {
            return Err(ConfigError::KeyInsideRoot);
        }
        if config.index_files.iter().any(|name| {
            name.is_empty()
                || name.starts_with('.')
                || name.ends_with(['.', ' '])
                || name.contains(['/', '\\', ':'])
        }) {
            return Err(ConfigError::InvalidIndex);
        }
        Ok(config)
    }
}
