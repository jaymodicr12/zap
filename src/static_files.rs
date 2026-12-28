use crate::routing::{ServerResponse, buffered, plain};
use bytes::Bytes;
use futures_util::StreamExt;
use http::{HeaderMap, Method, Response, StatusCode, header};
use http_body_util::{BodyExt, StreamBody};
use hyper::body::Frame;
use std::{path::Path, time::SystemTime};
use tokio::{fs::File, io::AsyncReadExt};
use tokio_util::io::ReaderStream;

pub async fn serve(method: &Method, path: &Path, headers: &HeaderMap) -> ServerResponse {
    if method != Method::GET && method != Method::HEAD {
        let mut response = plain(StatusCode::METHOD_NOT_ALLOWED, "Method not allowed.\n");
        response
            .headers_mut()
            .insert(header::ALLOW, "GET, HEAD".parse().unwrap());
        return response;
    }
    let file = match File::open(path).await {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return plain(StatusCode::NOT_FOUND, "Not found.\n");
        }
        Err(_) => return plain(StatusCode::FORBIDDEN, "Forbidden.\n"),
    };
    let Ok(metadata) = file.metadata().await else {
        return plain(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not read file metadata.\n",
        );
    };
    let length = metadata.len();
    let mut response = Response::builder()
        .header(header::CACHE_CONTROL, "no-cache")
        .header("x-content-type-options", "nosniff");
    if let Ok(modified) = metadata.modified()
        && let Ok(age) = modified.duration_since(SystemTime::UNIX_EPOCH)
    {
        let tag = format!("W/\"{length:x}-{:x}\"", age.as_nanos());
        response = response.header(header::ETAG, &tag);
        if headers.get_all(header::IF_NONE_MATCH).iter().any(|value| {
            value.to_str().is_ok_and(|list| {
                list.split(',').any(|candidate| {
                    let candidate = candidate.trim();
                    candidate == "*"
                        || candidate.strip_prefix("W/").unwrap_or(candidate) == &tag[2..]
                })
            })
        }) {
            return response
                .status(StatusCode::NOT_MODIFIED)
                .body(buffered(Bytes::new()))
                .unwrap();
        }
    }
    let content_type = mime_guess::from_path(path).first_or_octet_stream();
    let body = if method == Method::HEAD {
        buffered(Bytes::new())
    } else {
        let stream = ReaderStream::with_capacity(file.take(length), 64 * 1024);
        StreamBody::new(stream.map(|chunk| chunk.map(Frame::data))).boxed()
    };
    response
        .header(header::CONTENT_TYPE, content_type.as_ref())
        .header(header::CONTENT_LENGTH, length)
        .body(body)
        .unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn streamed_file_revalidates_and_head_has_no_body() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("site.css");
        let data = vec![b'a'; 150_000];
        std::fs::write(&path, &data).unwrap();
        let mut headers = HeaderMap::new();
        let get = serve(&Method::GET, &path, &headers).await;
        let tag = get.headers()[header::ETAG].clone();
        assert_eq!(get.into_body().collect().await.unwrap().to_bytes(), data);
        let head = serve(&Method::HEAD, &path, &headers).await;
        assert_eq!(head.headers()[header::CONTENT_LENGTH], "150000");
        assert!(
            head.into_body()
                .collect()
                .await
                .unwrap()
                .to_bytes()
                .is_empty()
        );
        headers.insert(header::IF_NONE_MATCH, tag);
        let cached = serve(&Method::GET, &path, &headers).await;
        assert_eq!(cached.status(), StatusCode::NOT_MODIFIED);
        assert!(
            cached
                .into_body()
                .collect()
                .await
                .unwrap()
                .to_bytes()
                .is_empty()
        );
        std::fs::write(&path, "changed").unwrap();
        assert_eq!(
            serve(&Method::GET, &path, &headers).await.status(),
            StatusCode::OK
        );
    }
}
