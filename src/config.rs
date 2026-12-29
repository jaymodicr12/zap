use serde::Deserialize;
use std::{
    collections::BTreeMap,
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
    pub sites: BTreeMap<String, PathBuf>,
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
    pub ini: Option<PathBuf>,
    #[serde(default = "default_workers")]
    pub workers: usize,
    pub max_workers: Option<usize>,
    #[serde(default = "default_idle_timeout")]
    pub idle_timeout_seconds: u64,
    #[serde(default = "default_max_requests")]
    pub max_requests: usize,
}

fn default_workers() -> usize {
    2
}

fn default_idle_timeout() -> u64 {
    30
}

impl PhpPool {
    pub fn worker_limit(&self) -> usize {
        self.max_workers.unwrap_or(self.workers)
    }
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
            sites: BTreeMap::new(),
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
    #[error(
        "php_pool requires 1 <= workers <= max_workers <= 64, positive max_requests and idle_timeout_seconds between 1 and 86400"
    )]
    InvalidPool,
    #[error("cannot resolve php_pool.executable: {0}")]
    PhpExecutable(std::io::Error),
    #[error("cannot resolve php_pool.ini: {0}")]
    PhpIni(std::io::Error),
    #[error("php_pool.executable must be a regular executable file")]
    InvalidExecutable,
    #[error("php_pool.ini must be a readable file")]
    InvalidIni,
    #[error("invalid site hostname: {0}")]
    InvalidSite(String),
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
            if pool.workers == 0
                || !(pool.workers..=64).contains(&pool.worker_limit())
                || pool.max_requests == 0
                || !(1..=86400).contains(&pool.idle_timeout_seconds)
            {
                return Err(ConfigError::InvalidPool);
            }
            if config.php_backend.is_some() {
                return Err(ConfigError::ConflictingPhp);
            }
            pool.executable = base
                .join(&pool.executable)
                .canonicalize()
                .map_err(ConfigError::PhpExecutable)?;
            let metadata = pool
                .executable
                .metadata()
                .map_err(ConfigError::PhpExecutable)?;
            if !metadata.is_file() {
                return Err(ConfigError::InvalidExecutable);
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if metadata.permissions().mode() & 0o111 == 0 {
                    return Err(ConfigError::InvalidExecutable);
                }
            }
            if let Some(ini) = &mut pool.ini {
                *ini = base
                    .join(&ini)
                    .canonicalize()
                    .map_err(ConfigError::PhpIni)?;
                if !ini.is_file() || fs::File::open(ini).is_err() {
                    return Err(ConfigError::InvalidIni);
                }
            }
        } else if config.php_backend.is_none() {
            config.php_backend = Some(([127, 0, 0, 1], 9000).into());
        }
        if config.sites.is_empty() {
            config.document_root = resolve_root(base, &config.document_root)?;
        }
        for (host, root) in &mut config.sites {
            if host.len() > 253
                || !host.split('.').all(|label| {
                    !label.is_empty()
                        && label.len() <= 63
                        && !label.starts_with('-')
                        && !label.ends_with('-')
                        && label
                            .bytes()
                            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
                })
            {
                return Err(ConfigError::InvalidSite(host.clone()));
            }
            *root = resolve_root(base, root)?;
        }
        if let Some(tls) = &mut config.tls {
            tls.certificate = base.join(&tls.certificate);
            tls.private_key = base.join(&tls.private_key);
        }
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
        if let Some(tls) = &config.tls {
            let key = tls
                .private_key
                .canonicalize()
                .map_err(ConfigError::KeyPath)?;
            if key.starts_with(&config.document_root)
                || config.sites.values().any(|root| key.starts_with(root))
            {
                return Err(ConfigError::KeyInsideRoot);
            }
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

fn resolve_root(base: &Path, root: &Path) -> Result<PathBuf, ConfigError> {
    let path = base.join(root);
    let root = path
        .canonicalize()
        .map_err(|source| ConfigError::DocumentRoot { path, source })?;
    if !root.is_dir() {
        return Err(ConfigError::NotDirectory);
    }
    Ok(root)
}
