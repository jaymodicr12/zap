//! Opt-in end-to-end tests using a real local php-cgi executable.
//! Run with ZAP_TEST_PHP_CGI set to its full path.
use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    path::Path,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

struct Process(Child);
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn wait_for_port(port: u16, child: &mut Child) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if TcpStream::connect(("127.0.0.1", port)).is_ok() {
            return;
        }
        assert!(
            child.try_wait().unwrap().is_none(),
            "test process exited before listening"
        );
        assert!(
            Instant::now() < deadline,
            "test process did not start on port {port}"
        );
        thread::sleep(Duration::from_millis(50));
    }
}

fn request(port: u16, message: &str) -> String {
    let mut socket = TcpStream::connect(("127.0.0.1", port)).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    socket.write_all(message.as_bytes()).unwrap();
    let mut output = String::new();
    socket.read_to_string(&mut output).unwrap();
    output
}

#[test]
#[ignore = "requires php-cgi; set ZAP_TEST_PHP_CGI and run cargo test -- --ignored"]
fn php_requests_cookies_uploads_and_rewrites() {
    let php = std::env::var_os("ZAP_TEST_PHP_CGI").expect("set ZAP_TEST_PHP_CGI to php-cgi");
    assert!(
        Path::new(&php).is_file(),
        "ZAP_TEST_PHP_CGI must point to php-cgi"
    );
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("index.php"), r#"<?php
header('Content-Type: text/plain');
header('Set-Cookie: first=one; Path=/', false);
header('Set-Cookie: second=two; Path=/', false);
echo 'uri=' . $_SERVER['REQUEST_URI'] . "\n";
echo 'script=' . $_SERVER['SCRIPT_NAME'] . "\n";
echo 'cookie=' . ($_COOKIE['session'] ?? '') . "\n";
echo 'other_cookie=' . ($_COOKIE['other'] ?? '') . "\n";
echo 'field=' . ($_POST['field'] ?? '') . "\n";
echo 'upload=' . (isset($_FILES['file']) ? file_get_contents($_FILES['file']['tmp_name']) : '') . "\n";
"#).unwrap();
    std::fs::write(root.path().join("style.css"), "body {} ").unwrap();
    let php_port = free_port();
    let mut php = Process(
        Command::new(php)
            .args(["-b", &format!("127.0.0.1:{php_port}")])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    wait_for_port(php_port, &mut php.0);
    let zap_port = free_port();
    let config = root.path().join("zap.toml");
    std::fs::write(&config, format!("listen = \"127.0.0.1:{zap_port}\"\ndocument_root = '.'\nphp_backend = \"127.0.0.1:{php_port}\"\n")).unwrap();
    let mut zap = Process(
        Command::new(env!("CARGO_BIN_EXE_zap-server"))
            .arg(&config)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    wait_for_port(zap_port, &mut zap.0);

    let response = request(
        zap_port,
        "GET /hello-world/?x=1 HTTP/1.1\r\nHost: localhost\r\nCookie: session=abc\r\nCookie: other=def\r\nConnection: close\r\n\r\n",
    );
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(response.contains("uri=/hello-world/?x=1\n"), "{response}");
    assert!(response.contains("script=/index.php\n"), "{response}");
    assert!(response.contains("cookie=abc\n"), "{response}");
    assert!(response.contains("other_cookie=def\n"), "{response}");
    assert_eq!(
        response.to_ascii_lowercase().matches("set-cookie:").count(),
        2,
        "{response}"
    );

    let body = "--boundary\r\nContent-Disposition: form-data; name=\"field\"\r\n\r\nhello\r\n--boundary\r\nContent-Disposition: form-data; name=\"file\"; filename=\"test.txt\"\r\nContent-Type: text/plain\r\n\r\nfile content\r\n--boundary--\r\n";
    let response = request(
        zap_port,
        &format!(
            "POST /index.php HTTP/1.1\r\nHost: localhost\r\nContent-Type: multipart/form-data; boundary=boundary\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        ),
    );
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(response.contains("field=hello\n"), "{response}");
    assert!(response.contains("upload=file content\n"), "{response}");

    let response = request(
        zap_port,
        "GET /style.css HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
    );
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(
        response
            .to_ascii_lowercase()
            .contains("content-type: text/css"),
        "{response}"
    );
    let tag = response
        .lines()
        .find_map(|line| line.strip_prefix("etag: "))
        .expect("static responses include an ETag");
    let cached = request(
        zap_port,
        &format!(
            "GET /style.css HTTP/1.1\r\nHost: localhost\r\nIf-None-Match: {tag}\r\nConnection: close\r\n\r\n"
        ),
    );
    assert!(cached.starts_with("HTTP/1.1 304"), "{cached}");
    assert!(cached.ends_with("\r\n\r\n"));
    let head = request(
        zap_port,
        "HEAD /style.css HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
    );
    assert!(head.contains("content-length: 8\r\n"), "{head}");
    assert!(head.ends_with("\r\n\r\n"));
}
