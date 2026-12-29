# ZAP on Linux

These instructions target a Linux x64 VPS running Ubuntu 24.04 with systemd. Build from the project root with Rust and Cargo installed, or use the Linux package from [GitHub Releases](https://github.com/jaymodicr12/zap/releases). The archive includes the server and service files. Install the PHP packages on the VPS for either method.

```sh
sudo apt update
sudo apt install php-cgi php-mysql php-curl php-gd php-intl php-mbstring php-xml php-zip
```

For a source build, also install build tools and run the tests.

```sh
sudo apt install build-essential
cargo build --release --locked
ZAP_TEST_PHP_CGI=/usr/bin/php-cgi cargo test --locked -- --ignored
bash tests/linux-smoke.sh
```

For a release download, replace the example tag with a published version. Verify the archive before extracting it.

```sh
tag=v1.0.0
base="https://github.com/jaymodicr12/zap/releases/download/$tag"
curl -fLO "$base/zap-linux-x64.tar.gz"
curl -fLO "$base/zap-linux-x64.tar.gz.sha256"
sha256sum -c zap-linux-x64.tar.gz.sha256
tar -xzf zap-linux-x64.tar.gz
cd zap-linux
```

## Install

Run these commands on a new host. For the downloaded archive, use `./zap-server` instead of `target/release/zap-server` and `linux/` instead of `packaging/linux/`. The service expects a preconfigured WordPress site at `/srv/zap`, with its database available separately.

```sh
sudo useradd --system --user-group --no-create-home --shell /usr/sbin/nologin zap
sudo install -m 0755 target/release/zap-server /usr/local/bin/zap-server
sudo install -d -o root -g zap -m 0750 /etc/zap /srv/zap
sudo install -o root -g zap -m 0640 packaging/linux/zap.toml /etc/zap/zap.toml
sudo install -m 0644 packaging/linux/zap.service /etc/systemd/system/zap.service
```

Copy the site into `/srv/zap` with `index.php`, `wp-config.php` and `wp-content/`. Give the `zap` group read access and directory traversal. Give the service account write access only where needed under `wp-content`, such as uploads. The service requires that directory to exist. Keep secrets, backups and keys outside the web root when possible.

```sh
sudo systemctl daemon-reload
sudo -u zap /usr/local/bin/zap-server check --config /etc/zap/zap.toml
sudo systemctl enable --now zap.service
curl -i http://127.0.0.1:8081/
sudo journalctl -u zap.service -f
```

The service listens on loopback. Access logs contain host, method, path, status and time to prepare the response. Errors and PHP worker events also go to the journal. The `zap_access` logging target can be filtered with `RUST_LOG=info,zap_access=off`.

## HTTPS and renewals

Obtain a certificate for your domain using [Certbot](https://eff-certbot.readthedocs.io/en/stable/using.html) with a separate validation method such as DNS. The default loopback listener cannot accept public ACME challenges. Edit the example domain in `renew-tls.sh` to match the certificate lineage, then install the deploy hook.

```sh
sudo install -m 0755 packaging/linux/renew-tls.sh /etc/letsencrypt/renewal-hooks/deploy/zap-tls
sudo env RENEWED_LINEAGE=/etc/letsencrypt/live/example.com /etc/letsencrypt/renewal-hooks/deploy/zap-tls
```

Replace `example.com` with the same domain. The hook copies the key and chain to root-owned files readable by the service group. Add the following section to `/etc/zap/zap.toml` and restart the service once.

```toml
[tls]
certificate = "/etc/zap/tls/fullchain.pem"
private_key = "/etc/zap/tls/privkey.pem"
```

Check that Certbot's renewal timer is active and run `sudo certbot renew --dry-run`. After a successful renewal the hook sends SIGHUP via `systemctl reload zap`. New connections use the updated certificate. If loading fails, ZAP keeps the previous certificate and logs the error. Other configuration changes require `systemctl restart zap`. SIGTERM drains active connections before stopping PHP workers. A restart can briefly interrupt new connections.

## Serve a domain on the VPS

Start with one site you control. Point its DNS A record at the VPS. Configure the certificate first, then edit the existing top-level `listen` setting and replace `document_root` with a `[sites]` table at the end of the file. The service has permission to bind port 443 as the unprivileged `zap` user.

```toml
listen = "0.0.0.0:443"
```

```toml
[sites]
"example.com" = "/srv/zap"
```

Keep the existing `[php_pool]` and `[tls]` sections. Set WordPress's home and site URLs to `https://example.com` and use a database local to the VPS or on a private network. Allow inbound TCP 443 in the provider firewall and the host firewall. This configuration serves HTTPS only. Keep FastCGI and the database private. Check the configuration and test from a second machine.

```sh
sudo -u zap /usr/local/bin/zap-server check -c /etc/zap/zap.toml
sudo systemctl restart zap
curl -I https://example.com/
curl -I https://example.com/wp-login.php
curl -I https://example.com/wp-config.php
```

Expect 403 for `wp-config.php`. Verify that an existing permalink loads, then test login and an upload. Check the journal after a restart and a renewal. For multiple sites, use a certificate covering each listed name and adjust the unit's writable paths. Run separate service accounts and PHP pools for customers who should be isolated from each other.

## Publish a Linux package

After the changes are committed and the CI jobs pass, tag the tested commit with a new version matching `Cargo.toml`. A push of a `v*` tag triggers the Linux release job after Windows and Linux pass. It checks the binary version and checksum, then creates a **draft** GitHub release with the archive and SHA-256 file. Ordinary pushes produce temporary CI artifacts.

```sh
git tag -a v1.0.0 -m "ZAP 1.0.0"
git push origin v1.0.0
```

Use a fresh version for later releases. Review the draft and verify the package on a staging VPS before publishing it. Test the service under the intended account, confirm WordPress login, uploads and permalinks, exercise renewal and restart, and compare load and memory use against the site's traffic targets. Installation and site configuration happen separately on each VPS.
