//! Minimal FastCGI responder client. One TCP connection is opened per request,
//! which keeps process isolation and failure handling straightforward for v0.1.
use bytes::Bytes;
use std::{collections::BTreeMap, net::SocketAddr};
use thiserror::Error;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};

const VERSION_1: u8 = 1;
const BEGIN_REQUEST: u8 = 1;
const END_REQUEST: u8 = 3;
const PARAMS: u8 = 4;
const STDIN: u8 = 5;
const STDOUT: u8 = 6;
const STDERR: u8 = 7;
const GET_VALUES: u8 = 9;
const GET_VALUES_RESULT: u8 = 10;
const RESPONDER: u16 = 1;
const REQUEST_ID: u16 = 1;

#[derive(Debug, Error)]
pub enum Error {
    #[error("No PHP workers available")]
    Unavailable,
    #[error("FastCGI connection failed: {0}")]
    Connect(#[source] std::io::Error),
    #[error("FastCGI I/O failed: {0}")]
    Io(#[source] std::io::Error),
    #[error("FastCGI sent an invalid record")]
    InvalidRecord,
    #[error("FastCGI response exceeded configured limit of {0} bytes")]
    ResponseTooLarge(usize),
    #[error("PHP terminated with FastCGI application status {0}")]
    AppStatus(u32),
}

#[derive(Debug)]
pub struct Response {
    pub stdout: Bytes,
    pub stderr: Bytes,
}

// A listening socket can accept TCP connections before PHP is ready. A
// management query checks the FastCGI loop without executing a PHP script.
pub async fn check_ready(mut stream: TcpStream) -> Result<(), Error> {
    let mut query = Vec::new();
    encode_param(&mut query, b"FCGI_MAX_CONNS", b"");
    write_record(&mut stream, GET_VALUES, &query).await?;
    match read_record(&mut stream).await? {
        (GET_VALUES_RESULT, 0, _) => Ok(()),
        _ => Err(Error::InvalidRecord),
    }
}

pub async fn execute(
    backend: SocketAddr,
    params: &BTreeMap<String, String>,
    body: &[u8],
    max_response_bytes: usize,
) -> Result<Response, Error> {
    let mut stream = TcpStream::connect(backend).await.map_err(Error::Connect)?;
    write_record(&mut stream, BEGIN_REQUEST, &begin_request_body()).await?;

    let mut encoded = Vec::new();
    for (name, value) in params {
        encode_param(&mut encoded, name.as_bytes(), value.as_bytes());
    }
    write_chunks(&mut stream, PARAMS, &encoded).await?;
    write_record(&mut stream, PARAMS, &[]).await?;
    write_chunks(&mut stream, STDIN, body).await?;
    write_record(&mut stream, STDIN, &[]).await?;
    stream.flush().await.map_err(Error::Io)?;

    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    loop {
        let (kind, request_id, content) = read_record(&mut stream).await?;
        if request_id != REQUEST_ID {
            return Err(Error::InvalidRecord);
        }
        match kind {
            STDOUT => {
                if stdout.len().saturating_add(content.len()) > max_response_bytes {
                    return Err(Error::ResponseTooLarge(max_response_bytes));
                }
                stdout.extend_from_slice(&content);
            }
            STDERR => {
                // Error output is useful for logging, but must not grow without bound.
                let available = 64 * 1024usize - stderr.len().min(64 * 1024);
                stderr.extend_from_slice(&content[..content.len().min(available)]);
            }
            END_REQUEST => {
                if content.len() != 8 || content[4] != 0 {
                    return Err(Error::InvalidRecord);
                }
                let app_status =
                    u32::from_be_bytes(content[0..4].try_into().expect("length checked"));
                if app_status != 0 {
                    return Err(Error::AppStatus(app_status));
                }
                break;
            }
            _ => {}
        }
    }
    Ok(Response {
        stdout: stdout.into(),
        stderr: stderr.into(),
    })
}

async fn write_chunks(stream: &mut TcpStream, kind: u8, data: &[u8]) -> Result<(), Error> {
    for chunk in data.chunks(u16::MAX as usize) {
        write_record(stream, kind, chunk).await?;
    }
    Ok(())
}

async fn write_record(stream: &mut TcpStream, kind: u8, content: &[u8]) -> Result<(), Error> {
    let length: u16 = content.len().try_into().map_err(|_| Error::InvalidRecord)?;
    let padding = (8 - (content.len() % 8)) % 8;
    let request_id = match kind {
        GET_VALUES | GET_VALUES_RESULT => 0,
        _ => REQUEST_ID,
    };
    let header = [
        VERSION_1,
        kind,
        0,
        request_id as u8,
        (length >> 8) as u8,
        length as u8,
        padding as u8,
        0,
    ];
    stream.write_all(&header).await.map_err(Error::Io)?;
    stream.write_all(content).await.map_err(Error::Io)?;
    if padding != 0 {
        stream
            .write_all(&[0; 7][..padding])
            .await
            .map_err(Error::Io)?;
    }
    Ok(())
}

async fn read_record(stream: &mut TcpStream) -> Result<(u8, u16, Vec<u8>), Error> {
    let mut header = [0; 8];
    stream.read_exact(&mut header).await.map_err(Error::Io)?;
    if header[0] != VERSION_1 {
        return Err(Error::InvalidRecord);
    }
    let request_id = u16::from_be_bytes([header[2], header[3]]);
    let length = u16::from_be_bytes([header[4], header[5]]) as usize;
    let padding = header[6] as usize;
    let mut content = vec![0; length];
    stream.read_exact(&mut content).await.map_err(Error::Io)?;
    if padding > 0 {
        let mut ignored = vec![0; padding];
        stream.read_exact(&mut ignored).await.map_err(Error::Io)?;
    }
    Ok((header[1], request_id, content))
}

fn begin_request_body() -> [u8; 8] {
    [(RESPONDER >> 8) as u8, RESPONDER as u8, 0, 0, 0, 0, 0, 0]
}

fn encode_param(target: &mut Vec<u8>, name: &[u8], value: &[u8]) {
    encode_length(target, name.len());
    encode_length(target, value.len());
    target.extend_from_slice(name);
    target.extend_from_slice(value);
}

fn encode_length(target: &mut Vec<u8>, length: usize) {
    if length < 128 {
        target.push(length as u8);
    } else {
        let value = u32::try_from(length).expect("FastCGI parameter fits u32") | 0x8000_0000;
        target.extend_from_slice(&value.to_be_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn readiness_requires_a_fastcgi_reply() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap())
            .await
            .unwrap();
        let (mut server, _) = listener.accept().await.unwrap();
        let mut probe = std::pin::pin!(check_ready(client));
        tokio::select! {
            result = &mut probe => panic!("probe finished before a reply: {result:?}"),
            query = read_record(&mut server) => {
                let (kind, id, content) = query.unwrap();
                assert_eq!((kind, id), (GET_VALUES, 0));
                assert!(!content.is_empty());
            }
        }
        write_record(&mut server, GET_VALUES_RESULT, &[])
            .await
            .unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(2), probe)
            .await
            .unwrap()
            .unwrap();
    }

    #[test]
    fn parameter_encoding_uses_short_and_long_lengths() {
        let mut out = Vec::new();
        encode_param(&mut out, b"A", &[b'x'; 130]);
        assert_eq!(out[0], 1);
        assert_eq!(&out[1..5], &(0x8000_0082u32.to_be_bytes()));
    }
}
