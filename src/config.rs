use serde::Deserialize;
use std::{
    fs,
    net::SocketAddr,
    path::{Path, PathBuf},
};
use thiserror::Error;

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Config {
    pub listen: SocketAddr,
    pub document_root: PathBuf,
    pub php_backend: Option<SocketAddr>,
    pub max_request_bytes: usize,
    pub max_response_bytes: usize,
    pub request_timeout_seconds: u64,
    pub max_connections: usize,
    pub wordpress_rewrite: bool,
    pub index_files: Vec<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            listen: "127.0.0.1:8080".parse().expect("valid default address"),
            document_root: PathBuf::from("./www"),
            php_backend: Some("127.0.0.1:9000".parse().expect("valid default address")),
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
    #[error("max_connections must be greater than zero")]
    NoConnections,
    #[error("max_request_bytes and max_response_bytes must be greater than zero")]
    NoBodyLimit,
    #[error("request_timeout_seconds must be greater than zero")]
    NoTimeout,
    #[error("index_files must contain only simple file names")]
    InvalidIndex,
    #[error("document_root must be a directory")]
    NotDirectory,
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
        if config.document_root.is_relative() {
            let base = path.parent().unwrap_or_else(|| Path::new("."));
            config.document_root = base.join(&config.document_root);
        }
        config.document_root =
            config
                .document_root
                .canonicalize()
                .map_err(|source| ConfigError::DocumentRoot {
                    path: config.document_root.clone(),
                    source,
                })?;
        if config.max_connections == 0 {
            return Err(ConfigError::NoConnections);
        }
        if config.max_request_bytes == 0 || config.max_response_bytes == 0 {
            return Err(ConfigError::NoBodyLimit);
        }
        if config.request_timeout_seconds == 0 {
            return Err(ConfigError::NoTimeout);
        }
        if !config.document_root.is_dir() {
            return Err(ConfigError::NotDirectory);
        }
        if config.index_files.iter().any(|name| {
            name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\', ':'])
        }) {
            return Err(ConfigError::InvalidIndex);
        }
        Ok(config)
    }
}
