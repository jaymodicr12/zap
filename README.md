# ZAP Web Server (v1.0.0)

ZAP is a Rust web server for static files and PHP applications such as WordPress. It uses Tokio for concurrent connections, Hyper for HTTP/1.1 and FastCGI to communicate with PHP. You can run it directly on Windows or Linux without Nginx or Apache.

**Status** · The Windows setup has been used for WordPress installation, login and plugin installation. The current build has been checked against the WordPress setup page over HTTPS. Use ZAP for local development and staging. Production readiness still needs sustained WordPress load tests, a permissions review and verification on the intended host.

[Quick start](#quick-start) · [Windows downloads](#windows-downloads) · [PHP](#enable-php) · [WordPress](#try-wordpress-locally) · [Linux and systemd](#linux-and-systemd) · [Configuration](#configuration) · [Troubleshooting](#troubleshooting) · [Tests and releases](#tests-and-releases)

## Quick start

Start with the included static page. You only need a current stable Rust toolchain with Cargo. Run these commands in PowerShell from the folder containing `Cargo.toml` and `zap.toml`.

```powershell
cargo build --release --locked
.\target\release\zap-server.exe check
.\target\release\zap-server.exe serve
```

Open [http://127.0.0.1:8080/](http://127.0.0.1:8080/). You should see **ZAP is serving this page** from `www/index.html`. Keep the terminal open and press Ctrl+C to stop the server. ZAP drains active requests before stopping any managed PHP workers.

On Linux, use the same build command and run `./target/release/zap-server check` followed by `./target/release/zap-server serve`.

### CLI commands

| Command | Behavior |
| --- | --- |
| `zap-server --help` | Show the command list. |
| `zap-server --version` | Print the binary version. |
| `zap-server check -c wordpress.toml` | Validate the TOML, local paths and configured TLS files. |
| `zap-server serve -c wordpress.toml` | Start the server using that configuration. |

Both commands use `zap.toml` in the current directory by default. Use `-c` or `--config` to select a file. A bare configuration path also starts the server. The `check` command runs before binding the port or starting PHP. Test a browser request to verify the listener, PHP and database.

## Windows downloads

For Windows x64, download a ZIP from [GitHub Releases](https://github.com/jaymodicr12/zap/releases). For a development build, sign in to GitHub and open **Actions → ZAP CI → successful push → Artifacts**. CI artifacts are available for 14 days. Choose the package for your setup.

| Artifact | Contents |
| --- | --- |
| `zap-windows` | Server, sample configuration and demo files. Use your own PHP installation for PHP requests. |
| `zap-windows-php` | The demo plus PHP CGI, extensions and `php.ini`. ZAP starts two PHP workers automatically. |

Extract the entire ZIP. Open PowerShell in the directory containing `zap-server.exe` and run `.\zap-server.exe check` followed by `.\zap-server.exe serve`. Open [the demo page](http://127.0.0.1:8080/) to confirm the server is running.

The bundled PHP build requires the Microsoft Visual C++ v14 x64 Redistributable. If PHP fails to start on a new PC, use the x64 installer linked in the [Windows PHP downloads](https://www.php.net/downloads.php?os=windows). WordPress also needs a separate MySQL or MariaDB server.

The Windows package uses a pinned PHP archive with a verified SHA-256 and includes PHP's license. To build it locally, run `cargo build --release --locked` followed by `.\packaging\windows\package.ps1` in a clean output directory. Use `-Destination` to select a new folder. The script checks the required extensions and writes the executable hash to `SHA256SUMS`.

### Windows security warnings

Check the exact product, detection name and file path in Windows Security → Protection history. A [SmartScreen warning](https://learn.microsoft.com/en-us/windows/apps/package-and-deploy/smartscreen-reputation) about an unrecognized app can reflect limited download history. A named malware detection needs investigation. Keep the file quarantined and submit the exact build to the antivirus vendor for review. For Defender, use [Microsoft's submission portal](https://www.microsoft.com/en-us/wdsi/filesubmission) as a software developer.

Compare the SHA-256 with the one printed in the GitHub Actions packaging log for that commit. A match confirms file identity. For published builds, use a trusted code signing certificate and timestamp the signed binary before packaging it. Signing identifies the publisher and helps reputation develop over time.

```powershell
Get-FileHash .\zap-server.exe -Algorithm SHA256
Get-AuthenticodeSignature .\zap-server.exe | Select-Object Status, SignerCertificate
```

## Enable PHP

With `zap-windows-php`, go straight to [the PHP probe](#verify-php). For a source build or the plain Windows demo, choose one of the following modes. The source examples use `.\target\release\zap-server.exe`. In an extracted package, use `.\zap-server.exe` instead.

### Use an existing PHP installation

The supplied `zap.toml` and `wordpress.toml` both use `php_backend = "127.0.0.1:9000"`. If a FastCGI service already listens there, use it. Otherwise, start PHP CGI in a separate PowerShell window and keep it running. Adjust the path for your installation.

```powershell
& 'C:\php\php-cgi.exe' -b 127.0.0.1:9000
```

Start ZAP with the default `serve` command from the quick start. On Linux, you can also point `php_backend` at a PHP-FPM TCP listener.

### Let ZAP manage PHP

For the demo, run `Copy-Item .\zap.toml .\php.local.toml` once. For WordPress, use the local configuration in the next section. **Remove the `php_backend` line** and append this table at the end of the copy. Adjust the paths to your PHP installation.

```toml
[php_pool]
executable = 'C:\php\php-cgi.exe'
ini = 'C:\php\php.ini'
workers = 2
max_requests = 500
```

The `ini` setting is optional. ZAP starts each worker on a separate loopback port, checks that it accepts connections and distributes requests to available workers. For the demo, run the following commands.

```powershell
.\target\release\zap-server.exe check -c php.local.toml
.\target\release\zap-server.exe serve -c php.local.toml
```

### Verify PHP

Open [http://127.0.0.1:8080/probe.php](http://127.0.0.1:8080/probe.php). Expect **ZAP reached PHP through FastCGI.** The probe also displays a local script path. Keep it in the local demo only.

### Scale the worker pool with traffic

Each worker handles one request at a time. The default pool keeps two workers ready and replaces each after 500 completed requests. ZAP also replaces workers that exit unexpectedly or fail a FastCGI exchange. A connection retry is possible only before ZAP sends request data.

To let the pool grow from two to six workers, add these two lines inside the existing `[php_pool]` table.

```toml
max_workers = 6
idle_timeout_seconds = 30
```

`workers` sets the number of PHP processes kept ready. When the number of active and waiting PHP requests exceeds the current pool size, ZAP starts extra workers up to `max_workers`. Extra workers retire after the idle timeout. A worker handling a request is exempt from idle retirement. Static files bypass the pool. If all workers are busy, requests wait within the existing request timeout.

Omit `max_workers` to keep a fixed pool. The maximum must be at least `workers` and at most 64. The idle timeout defaults to 30 seconds and accepts 1 to 86,400 seconds. Choose the cap based on available RAM, PHP memory use and database capacity. The access log and worker startup and retirement events help you check how the pool responds to traffic.

## Try WordPress locally

1. Download [WordPress](https://wordpress.org/download/) and extract its contents into `www/wordpress/`. Check that `www/wordpress/index.php` sits alongside `wp-admin/`, `wp-content/` and `wp-includes/`. For an existing site, restore the files and `wp-config.php` from your backup.
2. Start MySQL or MariaDB. For a fresh installation, create an empty database and a user with privileges on that database. Have the database name, username, password and host ready. Enable PHP's `mysqli` extension. For an existing site, use a separate local database copy.
3. Stop the demo server. For a first setup, create a machine-specific configuration using **one** of the commands below. If `wordpress.local.toml` already exists, reuse it.

   | Setup | PowerShell command |
   | --- | --- |
   | Source build with external PHP | `Copy-Item .\wordpress.toml .\wordpress.local.toml` |
   | Source build with managed PHP | `Copy-Item .\wordpress.toml .\wordpress.local.toml` then replace `php_backend` with the [managed pool](#let-zap-manage-php). |
   | Plain Windows demo | `Copy-Item .\zap.toml .\wordpress.local.toml` then keep `php_backend` or configure the managed pool. |
   | Bundled PHP download | `Copy-Item .\zap.toml .\wordpress.local.toml` then keep its existing `[php_pool]` table. |

   Check these top-level settings in `wordpress.local.toml` before any TOML tables. Edit existing keys in place.

   ```toml
   listen = "127.0.0.1:8081"
   document_root = "./www/wordpress"
   wordpress_rewrite = true
   index_files = ["index.php", "index.html"]
   ```

4. Start your external PHP service if using `php_backend`. With `[php_pool]`, ZAP starts PHP when you run `serve`. For either Windows download, replace `.\target\release\zap-server.exe` with `.\zap-server.exe` in both commands.

   ```powershell
   .\target\release\zap-server.exe check -c wordpress.local.toml
   .\target\release\zap-server.exe serve -c wordpress.local.toml
   ```

5. Open [http://localhost:8081/](http://localhost:8081/) and follow the installer. The WordPress directory is the web root, so the dashboard is at [http://localhost:8081/wp-admin/](http://localhost:8081/wp-admin/). If WordPress cannot write `wp-config.php`, follow the installer instructions to create it manually.
6. Sign in, upload an image and open a post using a pretty permalink. ZAP serves existing files directly and sends missing routes to `index.php` for WordPress to resolve. Missing PHP scripts return 404.

Use the same scheme, hostname and port as WordPress's home and site URLs. For an existing site configured with `127.0.0.1`, use that address throughout. The repository ignores `www/wordpress/` and `*.local.toml`. Back up the site files and database separately.

## Linux and systemd

The [Linux setup guide](packaging/linux/README.md) covers the x64 build, tagged releases, VPS installation, service logs, PHP workers, and automatic certificate renewal with Certbot.

## Domain-based sites

For several sites under the same account, replace `document_root` with a `[sites]` table at the end of the configuration. Use lowercase hostnames and a directory for each domain.

```toml
[sites]
"blog.example.com" = "/srv/blog"
"shop.example.com" = "/srv/shop"
```

ZAP selects the site from the HTTP Host header, ignoring the port. Unknown hosts receive HTTP 421. Each site uses its own `index.php` for WordPress permalinks. Missing PHP scripts return 404. Sites share a PHP backend, OS permissions, and one TLS certificate. Use a certificate covering all configured names and separate service accounts for mutually untrusted sites.

## HTTPS

To enable HTTPS, append this section at the end of your chosen TOML file. Use a PEM certificate chain and its matching private key. Paths are relative to the configuration file. Keep the key outside the document root.

```toml
[tls]
certificate = "./certs/fullchain.pem"
private_key = "./certs/privkey.pem"
```

Restart ZAP and use `https://` on the configured port. Each listener uses one scheme. The certificate must match the hostname or IP used in the browser. ZAP sets PHP's `HTTPS` and `REQUEST_SCHEME` variables. For an existing WordPress site, check that its configured URLs match the scheme and port. ZAP uses HTTP/1.1 with Rustls and the ring provider for TLS 1.2 and 1.3.

## Configuration

Paths are relative to the configuration file. Use single-quoted TOML strings for Windows paths such as `'C:\sites\wordpress'`. Keep top-level settings above `[php_pool]`, `[tls]` and `[sites]`. Run `check` before restarting ZAP to apply changes.

| Setting | Default | Effect |
| --- | --- | --- |
| `listen` | `127.0.0.1:8080` | Local HTTP or HTTPS listener. |
| `document_root` | `./www` | Directory served at `/` for a single site. |
| `max_connections` | 128 | Concurrent connections, including idle keep-alive connections. |
| `max_request_bytes` | 8 MiB | Maximum buffered request body. |
| `max_response_bytes` | 32 MiB | Maximum buffered PHP output. |
| `request_timeout_seconds` | 30 | Separate deadlines for reading a body and completing FastCGI, including queue time. Also sets the shutdown deadline. |
| `header_timeout_seconds` | 10 | Deadline for each TLS handshake and HTTP header read. |

ZAP streams static files in chunks of up to 64 KiB. A HEAD request reads file metadata only. Browsers can revalidate cached assets with `If-None-Match`. A matching ETag returns HTTP 304 without transferring the file again. The tag uses file length and modification time. PHP responses retain application cache controls. ZAP has no built-in full-page cache.

ZAP blocks direct requests to `wp-config.php`, common backup and key files, hidden paths and PHP scripts under uploads directories. Filesystem checks and file opening are separate operations. Restrict who can modify the document root and its links.

## Troubleshooting

ZAP logs requests, errors and PHP worker events to the terminal. Access entries include the host, method, path, status and time to prepare the response. To capture the WordPress server output in PowerShell, run `.\target\release\zap-server.exe serve -c wordpress.local.toml *> .\zap.log`. On Linux, use `sudo journalctl -u zap.service -f`. Set `RUST_LOG=info,zap_access=off` to hide access entries.

| Symptom | Check |
| --- | --- |
| Address already in use | Stop the other listener or change `listen` and use the new port in the browser. |
| 404 or the demo page appears | Check the selected configuration, `document_root` and `index.php`. For permalinks, enable `wordpress_rewrite`. |
| 502 or 504 | Check the external FastCGI address or managed worker logs. Check for slow PHP requests and a saturated pool. |
| WordPress redirects or login loops | Match the browser URL to the site's stored home and site URLs, including the port and scheme. |
| Database connection error | Check MySQL or MariaDB, the credentials in `wp-config.php` and PHP's `mysqli` extension. |
| Upload fails | Check `max_request_bytes`, PHP's `post_max_size` and `upload_max_filesize`, and write access to `wp-content/uploads`. |
| 403 or 421 | Check for a protected file or, for 421, a hostname missing from `[sites]`. |

## Tests and releases

Run `cargo test --locked` for the Rust suite. To exercise the FastCGI gateway with real PHP CGI on temporary local ports, run the additional tests in PowerShell.

```powershell
$env:ZAP_TEST_PHP_CGI = 'C:\php\php-cgi.exe'
cargo test --locked -- --ignored
```

The tests start isolated PHP processes and check worker distribution, scaling, idle retirement and recycling, rewritten URLs, request and response cookies, multipart uploads and static files. They use temporary files and need no WordPress database.

The [ZAP CI workflow](.github/workflows/ci.yml) runs on pushes and pull requests. Windows and Linux run Rust and PHP tests. Linux also checks formatting, Clippy and dependencies, then exercises TLS reload, PHP recycling and shutdown.

A successful push produces the Windows downloads and the `zap-linux-x64` archive with its SHA-256 file. Pushing a matching `v*` version tag triggers a **draft Linux release** after both jobs pass. See the [Linux guide](packaging/linux/README.md) for verification, systemd setup and release steps.

Commit the Rust source, tests, Cargo manifest and lockfile, workflow, documentation and sample configuration. Use a separate ignored file such as `wordpress.local.toml` for machine-specific settings. Keep WordPress data, credentials, certificates, database dumps and build output local.

## Request lifecycle

```text
Browser -> Hyper HTTP server -> router -> static file handler
                                      \-> FastCGI -> php-cgi / PHP-FPM -> WordPress -> MySQL
```

ZAP does not execute PHP itself. It translates an HTTP request into CGI variables and FastCGI records, sends them to PHP, then maps the CGI response headers and body back to HTTP.

For static files, ZAP guesses the MIME type from the extension and sends it in the HTTP `Content-Type` header. For example, HTML is `text/html` and CSS is `text/css`; the type tells a browser how to handle the content. PHP can set its own response content type.

ZAP is available under the [MIT License](LICENSE).

