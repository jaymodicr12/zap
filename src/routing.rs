use crate::{config::Config, fastcgi};
use bytes::Bytes;
use http::{
    HeaderMap, Method, Request, Response, StatusCode,
    header::{self, HeaderName, HeaderValue},
};
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Incoming;
use percent_encoding::percent_decode_str;
use std::{
    collections::BTreeMap,
    net::SocketAddr,
    path::{Component, Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::time::timeout;
use tracing::{debug, error, warn};

pub type ServerResponse = Response<Full<Bytes>>;

#[derive(Clone)]
pub struct App {
    config: Arc<Config>,
}

impl App {
    pub fn new(config: Config) -> Self {
        Self {
            config: Arc::new(config),
        }
    }

    pub async fn handle(
        &self,
        request: Request<Incoming>,
        remote_addr: SocketAddr,
    ) -> ServerResponse {
        let (parts, body) = request.into_parts();
        if let Some(length) = parts
            .headers
            .get(header::CONTENT_LENGTH)
            .and_then(|value| value.to_str().ok())
            .and_then(|s| s.parse::<usize>().ok())
            && length > self.config.max_request_bytes
        {
            return plain(
                StatusCode::PAYLOAD_TOO_LARGE,
                "Request body is too large.\n",
            );
        }
        let body = match timeout(
            Duration::from_secs(self.config.request_timeout_seconds),
            Limited::new(body, self.config.max_request_bytes).collect(),
        )
        .await
        {
            Ok(Ok(collected)) => collected.to_bytes(),
            Ok(Err(error)) if error.is::<http_body_util::LengthLimitError>() => {
                return plain(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "Request body is too large.\n",
                );
            }
            Ok(Err(error)) => {
                warn!(%error, "could not read request body");
                return plain(StatusCode::BAD_REQUEST, "Could not read request body.\n");
            }
            Err(_) => return plain(StatusCode::REQUEST_TIMEOUT, "Request body timed out.\n"),
        };
        self.route(
            parts.method,
            parts.uri,
            parts.version,
            parts.headers,
            body,
            remote_addr,
        )
        .await
    }

    async fn route(
        &self,
        method: Method,
        uri: http::Uri,
        version: http::Version,
        headers: HeaderMap,
        body: Bytes,
        remote_addr: SocketAddr,
    ) -> ServerResponse {
        if method != Method::GET
            && method != Method::HEAD
            && method != Method::POST
            && method != Method::PUT
            && method != Method::PATCH
            && method != Method::DELETE
            && method != Method::OPTIONS
        {
            return plain(StatusCode::METHOD_NOT_ALLOWED, "Method not allowed.\n");
        }
        let request_path = uri.path();
        let relative = match safe_relative_path(request_path) {
            Ok(path) => path,
            Err(()) => return plain(StatusCode::BAD_REQUEST, "Invalid request path.\n"),
        };
        if is_sensitive_path(&relative) {
            return plain(StatusCode::FORBIDDEN, "Forbidden.\n");
        }
        let candidate = self.config.document_root.join(&relative);
        let target = match self.resolve_target(&candidate, request_path).await {
            Ok(Some(target)) => target,
            Ok(None) if self.config.wordpress_rewrite => {
                let path = self.config.document_root.join("index.php");
                match self.checked_file(&path).await {
                    Ok(true) => Target::Php {
                        path,
                        script_name: "/index.php".into(),
                    },
                    Ok(false) => return plain(StatusCode::NOT_FOUND, "Not found.\n"),
                    Err(error) => {
                        error!(%error, "could not resolve WordPress front controller");
                        return plain(
                            StatusCode::INTERNAL_SERVER_ERROR,
                            "Unable to access document root.\n",
                        );
                    }
                }
            }
            Ok(None) => return plain(StatusCode::NOT_FOUND, "Not found.\n"),
            Err(error) => {
                warn!(%error, path = %candidate.display(), "file resolution failed");
                return plain(StatusCode::FORBIDDEN, "Forbidden.\n");
            }
        };

        match target {
            Target::Static(path) => self.serve_static(&method, path).await,
            Target::Php { path, script_name } => {
                self.serve_php(
                    method,
                    uri,
                    version,
                    headers,
                    body,
                    remote_addr,
                    path,
                    script_name,
                )
                .await
            }
        }
    }

    async fn resolve_target(
        &self,
        candidate: &Path,
        requested_path: &str,
    ) -> std::io::Result<Option<Target>> {
        let metadata = match tokio::fs::metadata(candidate).await {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        if metadata.is_dir() {
            for index in &self.config.index_files {
                let index_path = candidate.join(index);
                if self.checked_file(&index_path).await? {
                    let script_name = if requested_path == "/" {
                        format!("/{index}")
                    } else {
                        format!("{}/{}", requested_path.trim_end_matches('/'), index)
                    };
                    return Ok(Some(if is_php(&index_path) {
                        Target::Php {
                            path: index_path,
                            script_name,
                        }
                    } else {
                        Target::Static(index_path)
                    }));
                }
            }
            return Ok(None);
        }
        if !self.checked_file(candidate).await? {
            return Ok(None);
        }
        let script_name = if requested_path.is_empty() {
            "/".into()
        } else {
            requested_path.into()
        };
        Ok(Some(if is_php(candidate) {
            Target::Php {
                path: candidate.to_owned(),
                script_name,
            }
        } else {
            Target::Static(candidate.to_owned())
        }))
    }

    async fn checked_file(&self, path: &Path) -> std::io::Result<bool> {
        let metadata = match tokio::fs::metadata(path).await {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error),
        };
        if !metadata.is_file() {
            return Ok(false);
        }
        // Canonicalization after the metadata lookup prevents a symlink in www
        // from exposing a file outside of the configured document root.
        let real_path = tokio::fs::canonicalize(path).await?;
        Ok(real_path.starts_with(&self.config.document_root))
    }

    async fn serve_static(&self, method: &Method, path: PathBuf) -> ServerResponse {
        let data = match tokio::fs::read(&path).await {
            Ok(data) => data,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return plain(StatusCode::NOT_FOUND, "Not found.\n");
            }
            Err(error) => {
                error!(%error, path = %path.display(), "could not read static file");
                return plain(StatusCode::INTERNAL_SERVER_ERROR, "Could not read file.\n");
            }
        };
        let content_type = mime_guess::from_path(&path).first_or_octet_stream();
        let length = data.len();
        let response_body = if method == Method::HEAD {
            Bytes::new()
        } else {
            Bytes::from(data)
        };
        Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, content_type.as_ref())
            .header(header::CONTENT_LENGTH, length)
            .header("x-content-type-options", "nosniff")
            .body(Full::new(response_body))
            .expect("static response uses valid headers")
    }

    #[allow(clippy::too_many_arguments)]
    async fn serve_php(
        &self,
        method: Method,
        uri: http::Uri,
        version: http::Version,
        headers: HeaderMap,
        body: Bytes,
        remote_addr: SocketAddr,
        script_path: PathBuf,
        script_name: String,
    ) -> ServerResponse {
        let Some(backend) = self.config.php_backend else {
            return plain(
                StatusCode::SERVICE_UNAVAILABLE,
                "PHP FastCGI is not configured.\n",
            );
        };
        let params = cgi_params(
            &method,
            &uri,
            version,
            &headers,
            &body,
            remote_addr,
            &self.config.document_root,
            &script_path,
            &script_name,
        );
        let result = timeout(
            Duration::from_secs(self.config.request_timeout_seconds),
            fastcgi::execute(backend, &params, &body, self.config.max_response_bytes),
        )
        .await;
        match result {
            Ok(Ok(response)) => {
                if !response.stderr.is_empty() {
                    debug!(stderr = %String::from_utf8_lossy(&response.stderr), "PHP FastCGI stderr");
                }
                match parse_cgi_response(response.stdout, method == Method::HEAD) {
                    Ok(response) => response,
                    Err(error) => {
                        warn!(%error, "invalid PHP CGI response");
                        plain(
                            StatusCode::BAD_GATEWAY,
                            "PHP returned an invalid CGI response.\n",
                        )
                    }
                }
            }
            Ok(Err(error)) => {
                warn!(%error, "PHP FastCGI request failed");
                plain(StatusCode::BAD_GATEWAY, "PHP FastCGI request failed.\n")
            }
            Err(_) => {
                warn!(
                    timeout_seconds = self.config.request_timeout_seconds,
                    "PHP FastCGI request timed out"
                );
                plain(
                    StatusCode::GATEWAY_TIMEOUT,
                    "PHP FastCGI request timed out.\n",
                )
            }
        }
    }
}

enum Target {
    Static(PathBuf),
    Php { path: PathBuf, script_name: String },
}

fn safe_relative_path(path: &str) -> Result<PathBuf, ()> {
    let decoded = percent_decode_str(path).decode_utf8().map_err(|_| ())?;
    if decoded.contains('\\') || decoded.contains('\0') {
        return Err(());
    }
    let mut output = PathBuf::new();
    for component in Path::new(decoded.as_ref()).components() {
        match component {
            Component::RootDir | Component::CurDir => {}
            Component::Normal(part) => output.push(part),
            Component::ParentDir | Component::Prefix(_) => return Err(()),
        }
    }
    Ok(output)
}

fn is_php(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("php"))
}

fn is_sensitive_path(path: &Path) -> bool {
    path.components().any(|part| {
        let Component::Normal(name) = part else {
            return false;
        };
        let name = name.to_string_lossy().to_ascii_lowercase();
        name.starts_with('.')
            || name.ends_with('~')
            || [
                ".bak", ".backup", ".old", ".orig", ".sql", ".log", ".ini", ".env", ".dist",
                ".save", ".swp",
            ]
            .iter()
            .any(|suffix| name.ends_with(suffix))
    })
}

#[allow(clippy::too_many_arguments)]
fn cgi_params(
    method: &Method,
    uri: &http::Uri,
    version: http::Version,
    headers: &HeaderMap,
    body: &[u8],
    remote_addr: SocketAddr,
    document_root: &Path,
    script_path: &Path,
    script_name: &str,
) -> BTreeMap<String, String> {
    let mut params = BTreeMap::new();
    let host = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("localhost");
    let (server_name, server_port) = split_host(host);
    params.insert("GATEWAY_INTERFACE".into(), "CGI/1.1".into());
    // PHP installations with cgi.force_redirect enabled require this marker
    // before accepting a request from a web server/FastCGI gateway.
    params.insert("REDIRECT_STATUS".into(), "200".into());
    params.insert("SERVER_SOFTWARE".into(), "ZAP/0.1.0".into());
    params.insert(
        "SERVER_PROTOCOL".into(),
        match version {
            http::Version::HTTP_10 => "HTTP/1.0",
            _ => "HTTP/1.1",
        }
        .into(),
    );
    params.insert("REQUEST_METHOD".into(), method.as_str().into());
    params.insert(
        "REQUEST_URI".into(),
        uri.path_and_query()
            .map_or("/", |value| value.as_str())
            .into(),
    );
    params.insert(
        "QUERY_STRING".into(),
        uri.query().unwrap_or_default().into(),
    );
    params.insert("SCRIPT_NAME".into(), script_name.into());
    params.insert("SCRIPT_FILENAME".into(), cgi_path(script_path));
    params.insert("PATH_TRANSLATED".into(), cgi_path(script_path));
    params.insert("DOCUMENT_ROOT".into(), cgi_path(document_root));
    params.insert("SERVER_NAME".into(), server_name.into());
    params.insert("SERVER_PORT".into(), server_port.into());
    params.insert("REMOTE_ADDR".into(), remote_addr.ip().to_string());
    params.insert("REMOTE_PORT".into(), remote_addr.port().to_string());
    if !body.is_empty() {
        params.insert("CONTENT_LENGTH".into(), body.len().to_string());
    }
    for (name, value) in headers {
        let Ok(value) = value.to_str() else {
            continue;
        };
        if name == header::CONTENT_TYPE {
            params.insert("CONTENT_TYPE".into(), value.into());
            continue;
        }
        if name == header::CONTENT_LENGTH {
            continue;
        }
        // Never pass the client-controlled Proxy header as HTTP_PROXY: CGI
        // programs may interpret it as a proxy configuration environment variable.
        if name.as_str() == "proxy" {
            continue;
        }
        let cgi_name = format!("HTTP_{}", name.as_str().replace('-', "_").to_uppercase());
        let separator = if name == header::COOKIE { "; " } else { ", " };
        params
            .entry(cgi_name)
            .and_modify(|existing: &mut String| {
                existing.push_str(separator);
                existing.push_str(value);
            })
            .or_insert_with(|| value.into());
    }
    params
}

fn split_host(host: &str) -> (&str, &str) {
    if let Some((name, port)) = host.rsplit_once(':')
        && !name.contains(']')
        && port.chars().all(|ch| ch.is_ascii_digit())
    {
        return (name, port);
    }
    (host, "80")
}

/// `std::fs::canonicalize` uses a Windows verbatim (`\\?\\`) path. It is
/// ideal for our internal security check, but PHP CGI does not accept that
/// spelling in SCRIPT_FILENAME. Convert only when serializing CGI variables.
fn cgi_path(path: &Path) -> String {
    let value = path.to_string_lossy();
    if let Some(unc) = value.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{unc}")
    } else {
        value.strip_prefix(r"\\?\").unwrap_or(&value).into()
    }
}

fn parse_cgi_response(raw: Bytes, suppress_body: bool) -> Result<ServerResponse, &'static str> {
    let split = raw
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|index| (index, 4))
        .or_else(|| {
            raw.windows(2)
                .position(|window| window == b"\n\n")
                .map(|index| (index, 2))
        })
        .ok_or("missing header terminator")?;
    let (header_bytes, _) = raw.split_at(split.0);
    let body = raw.slice(split.0 + split.1..);
    let header_text = std::str::from_utf8(header_bytes).map_err(|_| "headers are not UTF-8")?;
    let mut builder = Response::builder();
    let mut status = StatusCode::OK;
    let mut has_status = false;
    let mut has_location = false;
    for line in header_text.lines() {
        let line = line.trim_end_matches('\r');
        if line.is_empty() {
            continue;
        }
        let (name, value) = line.split_once(':').ok_or("invalid header line")?;
        let name = name.trim();
        let value = value.trim_start();
        if name.eq_ignore_ascii_case("status") {
            let code = value
                .split_whitespace()
                .next()
                .ok_or("empty status")?
                .parse::<u16>()
                .map_err(|_| "invalid status")?;
            status = StatusCode::from_u16(code).map_err(|_| "invalid status")?;
            has_status = true;
        } else {
            let name =
                HeaderName::from_bytes(name.as_bytes()).map_err(|_| "invalid header name")?;
            if name == header::CONNECTION
                || name == header::TRANSFER_ENCODING
                || name == header::UPGRADE
            {
                continue;
            }
            if name == header::LOCATION {
                has_location = true;
            }
            let value =
                HeaderValue::from_bytes(value.as_bytes()).map_err(|_| "invalid header value")?;
            builder = builder.header(name, value);
        }
    }
    if has_location && !has_status {
        status = StatusCode::FOUND;
    }
    builder
        .status(status)
        .body(Full::new(if suppress_body { Bytes::new() } else { body }))
        .map_err(|_| "could not build response")
}

fn plain(status: StatusCode, message: &'static str) -> ServerResponse {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
        .header(header::CONTENT_LENGTH, message.len())
        .body(Full::new(Bytes::from_static(message.as_bytes())))
        .expect("fixed response is valid")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn path_rejects_traversal_even_when_encoded() {
        assert!(safe_relative_path("/%2e%2e/secret.txt").is_err());
        assert!(safe_relative_path("/assets/site.css").is_ok());
    }
    #[test]
    fn sensitive_paths_are_denied() {
        for path in [
            ".git/config",
            "wp-config.php.bak",
            "backup.SQL",
            "site/.env",
        ] {
            assert!(is_sensitive_path(Path::new(path)), "{path}");
        }
        assert!(!is_sensitive_path(Path::new("wp-content/style.css")));
    }

    #[tokio::test]
    async fn routing_serves_files_blocks_secrets_and_rewrites_missing_paths() {
        let root = std::env::temp_dir().join(format!(
            "zap-routing-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("index.php"), "<?php").unwrap();
        std::fs::write(root.join("style.css"), "body {}").unwrap();
        std::fs::write(root.join("wp-config.php.bak"), "secret").unwrap();
        let config = Config {
            document_root: root.canonicalize().unwrap(),
            php_backend: None,
            ..Config::default()
        };
        let app = App::new(config);
        let remote = "127.0.0.1:1234".parse().unwrap();
        for (path, expected) in [
            ("/style.css", StatusCode::OK),
            ("/wp-config.php.bak", StatusCode::FORBIDDEN),
            ("/a-permalink/", StatusCode::SERVICE_UNAVAILABLE),
        ] {
            let response = app
                .route(
                    Method::GET,
                    path.parse().unwrap(),
                    http::Version::HTTP_11,
                    HeaderMap::new(),
                    Bytes::new(),
                    remote,
                )
                .await;
            assert_eq!(response.status(), expected, "{path}");
        }
        std::fs::remove_file(root.join("index.php")).unwrap();
        std::fs::remove_file(root.join("style.css")).unwrap();
        std::fs::remove_file(root.join("wp-config.php.bak")).unwrap();
        std::fs::remove_dir(root).unwrap();
    }

    #[tokio::test]
    async fn body_limit_rejects_oversized_body() {
        let body = Full::new(Bytes::from_static(b"12345"));
        let error = Limited::new(body, 4).collect().await.unwrap_err();
        assert!(error.is::<http_body_util::LengthLimitError>());
    }
    #[test]
    fn cgi_status_and_headers_are_forwarded() {
        let response = parse_cgi_response(
            Bytes::from_static(
                b"Status: 201 Created\r\nContent-Type: text/plain\r\nX-Zap: yes\r\n\r\nok",
            ),
            false,
        )
        .unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);
        assert_eq!(response.headers()["x-zap"], "yes");
    }

    #[test]
    fn client_proxy_header_is_not_forwarded_to_cgi() {
        let mut headers = HeaderMap::new();
        headers.insert("proxy", HeaderValue::from_static("http://attacker.example"));
        let params = cgi_params(
            &Method::GET,
            &"/".parse().unwrap(),
            http::Version::HTTP_11,
            &headers,
            b"",
            "127.0.0.1:1234".parse().unwrap(),
            Path::new("."),
            Path::new("index.php"),
            "/index.php",
        );
        assert!(!params.contains_key("HTTP_PROXY"));
    }

    #[test]
    fn cgi_path_removes_windows_verbatim_prefix() {
        assert_eq!(
            cgi_path(Path::new(r"\\?\C:\site\index.php")),
            r"C:\site\index.php"
        );
    }
}
