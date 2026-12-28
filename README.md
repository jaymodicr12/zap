# ZAP Web Server (v0.1.0)

ZAP is available under the [MIT License](LICENSE).

ZAP serves static files and forwards PHP requests to a FastCGI backend. The Windows setup has been used for WordPress installation, login and plugin installation. The current build has been checked against the WordPress setup page over HTTPS.

Keep ZAP on `127.0.0.1` for local development. Public deployment still requires load testing, a review of filesystem permissions and isolation, and supervision for ZAP. Keep backups and credentials outside the document root.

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

### Let ZAP manage PHP

To start PHP automatically, remove the `php_backend` line from your configuration and add this section at the end. Use a local copy such as `wordpress.local.toml` for your machine's PHP path.

```toml
[php_pool]
executable = 'C:\php\php-cgi.exe'
workers = 2
max_requests = 500
```

Start ZAP with `cargo run --release -- wordpress.local.toml`. For a quick test without WordPress, use a copy of `zap.toml` with the same change and open `http://127.0.0.1:8080/probe.php`. ZAP starts each worker on a separate loopback port, checks that it accepts connections and distributes requests to available workers. Use the full path to the PHP CGI executable, or a path relative to the configuration file.

Each worker handles one request at a time. The pool supports 1 to 64 workers. The defaults are two workers and 500 completed requests per worker. ZAP replaces a worker after its last response, when it exits unexpectedly, or after a failed or timed-out FastCGI exchange. Requests wait for a free worker within `request_timeout_seconds`. A failure after sending a request can return 502 or 504. ZAP only retries a failed connection before it sends any request data.

Ctrl+C drains active HTTP requests before stopping the workers. Keep MySQL running separately for WordPress. With `php_backend` instead of `[php_pool]`, start PHP yourself as shown above.

## Try WordPress locally

For a site in `www/wordpress`, use the supplied `wordpress.toml` from the project directory. The site opens at `http://127.0.0.1:8081/`. Start PHP and MySQL first.

```powershell
cargo run --release -- wordpress.toml
```

After a Git reset, check for `www/wordpress/index.php` and `www/wordpress/wp-config.php`. Empty directories alone cannot run WordPress. Restore the site files and configuration from your backup, or extract a fresh WordPress distribution and use the installer with an empty database. The WordPress folder is ignored by Git. Keep a separate backup of the site and its database.

### Fresh installation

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

The supplied WordPress configuration uses external PHP CGI. To have ZAP start PHP, follow the managed PHP instructions above.

## HTTPS

To enable HTTPS, append this section at the end of your chosen TOML file. Use a PEM certificate chain and its matching private key. Paths are relative to the configuration file. Keep the key outside the document root.

```toml
[tls]
certificate = "./certs/fullchain.pem"
private_key = "./certs/privkey.pem"
```

Restart ZAP and use `https://` on the configured port. Each listener uses one scheme. The certificate must match the hostname or IP used in the browser. ZAP sets PHP's `HTTPS` and `REQUEST_SCHEME` variables. For an existing WordPress site, check that its configured URLs match the scheme and port. ZAP uses HTTP/1.1 with Rustls and the ring provider for TLS 1.2 and 1.3.

## Test the PHP gateway

The ordinary `cargo test` suite does not require PHP. To run the additional integration test with a real PHP CGI process on temporary local ports:

```powershell
$env:ZAP_TEST_PHP_CGI = 'C:\php\php-cgi.exe'
cargo test --locked -- --ignored
```

The tests start isolated PHP processes and check worker distribution and recycling, rewritten URLs, request and response cookies, multipart uploads and static files. They use temporary files and need no WordPress database.

## Test a GitHub push

The [ZAP CI workflow](.github/workflows/ci.yml) runs on pushes and pull requests. Open the repository's **Actions** tab, choose **ZAP CI**, then select the run for your commit. Windows and Linux run the Rust tests. Linux also checks formatting, runs Clippy and starts PHP CGI for the integration test. The PHP fixture uses a temporary directory and needs no WordPress database.

To try the Windows build, sign in to GitHub and download **zap-windows** from the successful push run's **Artifacts** section within 14 days. Extract the ZIP and open PowerShell in the folder containing `zap-server.exe` and `zap.toml`. Run:

```powershell
.\zap-server.exe
```

Open `http://127.0.0.1:8080/` and look for “ZAP is serving this page”. To check PHP, start PHP CGI as described above and open `http://127.0.0.1:8080/probe.php`. The demo contains only the server, sample configuration and two demo files. For WordPress, use the separate setup instructions above.

Commit the Rust source, tests, Cargo manifest and lockfile, workflow, documentation and sample configuration. Use a separate ignored file such as `wordpress.local.toml` for machine-specific settings. Keep WordPress data, credentials, certificates, database dumps and build output local.

## Configuration

`zap.toml` is loaded from the current directory by default. Pass another path as the only argument if desired:

```powershell
cargo run -- C:\sites\wordpress\zap.toml
```

The document root is resolved relative to the configuration file. `max_request_bytes` limits request bodies and `max_response_bytes` limits PHP output. Both are buffered. `request_timeout_seconds` limits body reading and FastCGI separately, and sets the shutdown deadline after Ctrl+C. `header_timeout_seconds` defaults to 10 seconds for each TLS handshake and HTTP header read. `max_connections` limits concurrent connections.

ZAP streams static files in chunks of up to 64 KiB. A HEAD request reads file metadata only. Browsers can revalidate cached assets with `If-None-Match`. A matching ETag returns HTTP 304 without transferring the file again. The tag uses file length and modification time. PHP responses retain application cache controls.

ZAP blocks direct requests to `wp-config.php`, common backup and key files, hidden paths and PHP scripts under uploads directories. Filesystem checks and file opening are separate operations. Restrict who can modify the document root and its links.

## Request lifecycle

```text
Browser -> Hyper HTTP server -> router -> static file handler
                                      \-> FastCGI -> php-cgi / PHP-FPM -> WordPress -> MySQL
```

ZAP does not execute PHP itself. It translates an HTTP request into CGI variables and FastCGI records, sends them to PHP, then maps the CGI response headers and body back to HTTP.

For static files, ZAP guesses the MIME type from the extension and sends it in the HTTP `Content-Type` header. For example, HTML is `text/html` and CSS is `text/css`; the type tells a browser how to handle the content. PHP can set its own response content type.

