# ZAP Web Server (v0.1.0)

ZAP is an experimental Rust HTTP server that serves static files and forwards PHP requests to a FastCGI backend. You can try installing WordPress locally with it, but WordPress installation, login, uploads and permalinks have not yet been verified. A static page and a PHP probe have been tested on Windows.

Keep ZAP on `127.0.0.1` for local development. It is not production-ready: TLS, process supervision and other security features are missing. Some common sensitive file names are blocked, but this is not a complete access-control policy; keep secrets and backups outside the document root. Do not expose it to a network or the internet.

## Run it

You need Rust and Cargo. From this folder in PowerShell:

```powershell
cargo test
cargo run
```

Open `http://127.0.0.1:8080`. ZAP serves `www/index.html` directly. Keep the window open; press Ctrl+C to stop ZAP. If port 8080 is occupied, change `listen` in `zap.toml` to `"127.0.0.1:8081"`, restart ZAP, and use port 8081 in the URLs below.

## Enable PHP

ZAP forwards `.php` requests over FastCGI. Start PHP CGI in a separate PowerShell window (this machine has PHP at `C:\php`; adjust the path if needed):

```powershell
& 'C:\php\php-cgi.exe' -b 127.0.0.1:9000
```

Keep PHP running and open `http://127.0.0.1:8080/probe.php`. A 502 or 504 means the backend connection failed or timed out; check the PHP window, the `php_backend` address and ZAP logs. Start PHP on port 9000 only if no other process is already listening there.

## Try WordPress locally

1. Download and extract WordPress from [wordpress.org](https://wordpress.org/download/) into, for example, `C:\sites\wordpress`. The directory should contain `index.php`, `wp-admin`, `wp-content` and `wp-includes`.
2. Start MySQL or MariaDB and create an empty database and a database user with privileges for it. Have the database name, username, password and host ready. PHP needs its `mysqli` extension enabled. You may use an existing WordPress database, but changes will affect that site; use a separate database or a backup for an isolated test.
3. Stop ZAP and edit `zap.toml` to point to WordPress and PHP:

   ```toml
   listen = "127.0.0.1:8081"
   document_root = 'C:\sites\wordpress'
   php_backend = "127.0.0.1:9000"
   wordpress_rewrite = true
   index_files = ["index.php", "index.html"]
   ```

   Adjust the path and port to your setup. Single-quoted TOML paths preserve Windows backslashes. With rewriting enabled, paths that do not name an existing file are sent to `index.php` for WordPress to resolve.
4. Ensure PHP CGI and MySQL are running, restart ZAP with `cargo run`, and open `http://127.0.0.1:8081/` using your configured port. For a fresh installation, follow the WordPress setup screens and enter your database details. If WordPress cannot write `wp-config.php`, follow its instructions to create it manually. An existing site may redirect to its stored site URL; use a separate local copy configured for the local URL.
5. Try the home page, dashboard login, media upload and a permalink. These workflows need testing with ZAP and may reveal compatibility gaps. Uploads are subject to PHP's upload settings and ZAP's `max_request_bytes`.

ZAP does not start PHP or MySQL automatically; keep both running while using WordPress.

## Test the PHP gateway

The ordinary `cargo test` suite does not require PHP. To run the additional integration test with a real PHP CGI process on temporary local ports:

```powershell
$env:ZAP_TEST_PHP_CGI = 'C:\php\php-cgi.exe'
cargo test --test php_integration -- --ignored
```

The test starts isolated ZAP and PHP processes, then checks a rewritten URL, request and response cookies, a multipart upload and a static file. It uses temporary files and does not need or alter a WordPress database. It does not replace a full WordPress installation test.

## Configuration

`zap.toml` is loaded from the current directory by default. Pass another path as the only argument if desired:

```powershell
cargo run -- C:\sites\wordpress\zap.toml
```

The document root is resolved relative to the configuration file, not the current working directory. `max_request_bytes` limits request bodies while they are read, `max_response_bytes` limits PHP output, `request_timeout_seconds` limits both body reading and the FastCGI operation separately, and `max_connections` limits concurrent connections. These controls are preliminary: static files and bounded request bodies are buffered in memory. Do not rely on these limits as production safeguards.

## Request lifecycle

```text
Browser -> Hyper HTTP server -> router -> static file handler
                                      \-> FastCGI -> php-cgi / PHP-FPM -> WordPress -> MySQL
```

ZAP does not execute PHP itself. It translates an HTTP request into CGI variables and FastCGI records, sends them to PHP, then maps the CGI response headers and body back to HTTP.

For static files, ZAP guesses the MIME type from the extension and sends it in the HTTP `Content-Type` header. For example, HTML is `text/html` and CSS is `text/css`; the type tells a browser how to handle the content. PHP can set its own response content type.

