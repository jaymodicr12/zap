//! Each worker owns a php-cgi process and advertises one available slot.
use crate::{config::PhpPool, fastcgi};
use std::{
    collections::BTreeMap,
    io,
    net::{Ipv4Addr, SocketAddr},
    process::Stdio,
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};
use tokio::{
    net::TcpStream,
    process::{Child, Command},
    sync::{Mutex, mpsc, oneshot},
    task::JoinSet,
    time::{sleep, timeout},
};
use tracing::{info, warn};

const STARTUP_TIMEOUT: Duration = Duration::from_secs(5);
const RESTART_DELAY: Duration = Duration::from_millis(250);

pub struct Pool {
    settings: PhpPool,
    demand: AtomicUsize,
    next_id: AtomicUsize,
    ready: mpsc::Sender<Slot>,
    available: Mutex<mpsc::Receiver<Slot>>,
    supervisors: Mutex<JoinSet<()>>,
}

// Count requests waiting for a slot as well as requests already running.
// Dropping a timed-out or cancelled request must also release its demand.
struct RequestGuard<'a>(&'a AtomicUsize);

impl Drop for RequestGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

struct Slot {
    address: SocketAddr,
    claim: oneshot::Sender<oneshot::Receiver<bool>>,
}

struct Worker {
    child: Child,
    address: SocketAddr,
}

impl Pool {
    pub async fn start(settings: &PhpPool) -> io::Result<Self> {
        let (ready, available) = mpsc::channel(settings.worker_limit());
        let mut supervisors = JoinSet::new();
        for id in 0..settings.workers {
            let worker = Worker::start(settings).await?;
            supervisors.spawn(supervise(id, settings.clone(), Some(worker), ready.clone()));
        }
        Ok(Self {
            settings: settings.clone(),
            demand: AtomicUsize::new(0),
            next_id: AtomicUsize::new(settings.workers),
            ready,
            available: Mutex::new(available),
            supervisors: Mutex::new(supervisors),
        })
    }

    pub async fn execute(
        &self,
        params: &BTreeMap<String, String>,
        body: &[u8],
        limit: usize,
    ) -> Result<fastcgi::Response, fastcgi::Error> {
        self.demand.fetch_add(1, Ordering::Relaxed);
        let _guard = RequestGuard(&self.demand);
        loop {
            if self.settings.worker_limit() > self.settings.workers {
                self.grow().await;
            }
            let slot = self
                .available
                .lock()
                .await
                .recv()
                .await
                .ok_or(fastcgi::Error::Unavailable)?;
            let (finished, result) = oneshot::channel();
            // An idle worker may have retired while its offer was queued.
            if slot.claim.send(result).is_err() {
                continue;
            }
            let result = fastcgi::execute(slot.address, params, body, limit).await;
            // A dropped sender (including a timeout) retires the worker. Only
            // a failed connect is safe to retry before sending a request.
            let _ = finished.send(result.is_ok());
            if !matches!(result, Err(fastcgi::Error::Connect(_))) {
                return result;
            }
        }
    }

    async fn grow(&self) {
        let mut tasks = self.supervisors.lock().await;
        while let Some(result) = tasks.try_join_next() {
            if let Err(error) = result {
                warn!(%error, "PHP supervisor failed");
            }
        }
        let target = self
            .demand
            .load(Ordering::Relaxed)
            .min(self.settings.worker_limit());
        while tasks.len() < target && !self.ready.is_closed() {
            let id = self.next_id.fetch_add(1, Ordering::Relaxed);
            info!(workers = tasks.len() + 1, "Growing PHP pool");
            tasks.spawn(supervise(
                id,
                self.settings.clone(),
                None,
                self.ready.clone(),
            ));
        }
    }

    pub async fn shutdown(&self) {
        self.available.lock().await.close();
        let mut tasks = self.supervisors.lock().await;
        while let Some(result) = tasks.join_next().await {
            if let Err(error) = result {
                warn!(%error, "PHP supervisor failed");
            }
        }
    }
}

impl Worker {
    async fn start(settings: &PhpPool) -> io::Result<Self> {
        timeout(STARTUP_TIMEOUT, Self::launch(settings)).await?
    }

    async fn launch(settings: &PhpPool) -> io::Result<Self> {
        let mut retries_left = 2;
        loop {
            let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
            let address = listener.local_addr()?;
            let mut command = Command::new(&settings.executable);
            if let Some(ini) = &settings.ini {
                command.arg("-c").arg(ini);
                if let Some(directory) = ini.parent() {
                    command.current_dir(directory);
                }
            }

            // On Unix php-cgi recognizes a listening socket on stdin as its
            // FastCGI endpoint. Keep the port bound across the whole handoff.
            #[cfg(unix)]
            command.stdin(Stdio::from(std::os::fd::OwnedFd::from(listener)));
            #[cfg(not(unix))]
            {
                // Windows php-cgi must bind its own TCP socket.
                drop(listener);
                command
                    .stdin(Stdio::null())
                    .arg("-b")
                    .arg(address.to_string());
            }

            let mut child = command
                .env("PHP_FCGI_MAX_REQUESTS", "0")
                .env_remove("PHP_FCGI_CHILDREN")
                .stdout(Stdio::null())
                .stderr(Stdio::inherit())
                .kill_on_drop(true)
                .spawn()?;
            drop(command);
            let check = async {
                loop {
                    if let Ok(stream) = TcpStream::connect(address).await {
                        return fastcgi::check_ready(stream).await.map_err(io::Error::other);
                    }
                    sleep(Duration::from_millis(25)).await;
                }
            };
            let status = tokio::select! {
                biased;
                status = child.wait() => status?,
                result = check => {
                    result?;
                    return Ok(Self { child, address });
                }
            };

            // php-cgi exits with 255 when its bind fails. Retry with a fresh
            // address within the original deadline, before serving any request.
            if cfg!(unix) || status.code() != Some(255) || retries_left == 0 {
                return Err(io::Error::other(format!(
                    "php-cgi exited during startup: {status}"
                )));
            }
            retries_left -= 1;
            warn!(%address, %status, retries_left, "Retrying PHP worker startup");
        }
    }
}

async fn supervise(
    id: usize,
    settings: PhpPool,
    mut worker: Option<Worker>,
    ready: mpsc::Sender<Slot>,
) {
    let extra = id >= settings.workers;
    // Spread the first retirements across the request budget so a busy pool
    // doesn't lose all its capacity at once. Later workers get the full limit.
    let mut budget = if extra {
        settings.max_requests
    } else {
        settings.max_requests - (settings.max_requests / settings.workers) * id
    };
    loop {
        let mut current = match worker.take() {
            Some(worker) => worker,
            None => tokio::select! {
                _ = ready.closed() => return,
                result = Worker::start(&settings) => match result {
                    Ok(worker) => worker,
                    Err(error) => {
                        warn!(id, %error, "PHP worker startup failed");
                        if extra { return; }
                        sleep(RESTART_DELAY).await;
                        continue;
                    }
                }
            },
        };
        info!(id, pid = ?current.child.id(), address = %current.address, "PHP worker ready");
        let mut completed = 0;
        let mut retired = false;
        let serve = async {
            while completed < budget {
                let (claim, mut claimed) = oneshot::channel();
                if ready
                    .send(Slot {
                        address: current.address,
                        claim,
                    })
                    .await
                    .is_err()
                {
                    break;
                }
                let result = if extra {
                    match timeout(
                        Duration::from_secs(settings.idle_timeout_seconds),
                        &mut claimed,
                    )
                    .await
                    {
                        Ok(result) => result,
                        Err(_) => {
                            // A claim can race the timeout. Close first, then
                            // honor any claim that was already accepted.
                            claimed.close();
                            match claimed.try_recv() {
                                Ok(finished) => Ok(finished),
                                Err(_) => {
                                    retired = true;
                                    break;
                                }
                            }
                        }
                    }
                } else {
                    claimed.await
                };
                let Ok(finished) = result else { break };
                if finished.await != Ok(true) {
                    break;
                }
                completed += 1;
            }
        };
        tokio::select! {
            _ = ready.closed() => {}
            status = current.child.wait() => warn!(id, ?status, "PHP worker exited"),
            _ = serve => {}
        }
        if current.child.id().is_some()
            && let Err(error) = current.child.kill().await
        {
            warn!(id, %error, "could not stop PHP worker");
        }
        if ready.is_closed() {
            return;
        }
        if retired {
            info!(id, "Retiring idle PHP worker");
            return;
        }
        if completed < budget {
            sleep(RESTART_DELAY).await;
        } else {
            info!(id, completed, "Recycling PHP worker");
        }
        budget = settings.max_requests;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn fixture(script_body: &str) -> (tempfile::TempDir, BTreeMap<String, String>) {
        let root = tempfile::tempdir().unwrap();
        let script = root.path().join("worker.php");
        std::fs::write(&script, script_body).unwrap();
        let params = BTreeMap::from([
            (
                "SCRIPT_FILENAME".into(),
                script.to_string_lossy().into_owned(),
            ),
            ("SCRIPT_NAME".into(), "/worker.php".into()),
            ("REQUEST_METHOD".into(), "GET".into()),
            ("REDIRECT_STATUS".into(), "200".into()),
        ]);
        (root, params)
    }

    fn pid(result: Result<fastcgi::Response, fastcgi::Error>) -> u32 {
        let response = result.unwrap();
        let output = std::str::from_utf8(&response.stdout).unwrap();
        output
            .split_once("\r\n\r\n")
            .unwrap()
            .1
            .trim()
            .parse()
            .unwrap()
    }

    #[tokio::test]
    #[ignore = "requires ZAP_TEST_PHP_CGI"]
    async fn workers_share_requests_and_recycle() {
        let executable = std::env::var_os("ZAP_TEST_PHP_CGI").expect("set ZAP_TEST_PHP_CGI");
        let settings = PhpPool {
            executable: executable.into(),
            ini: None,
            workers: 2,
            max_workers: None,
            idle_timeout_seconds: 30,
            max_requests: 2,
        };
        let (_root, params) = fixture("<?php echo getmypid();");
        let pool = Pool::start(&settings).await.unwrap();
        let mut pids = HashSet::new();
        for _ in 0..3 {
            let (first, second) = timeout(Duration::from_secs(10), async {
                tokio::join!(
                    pool.execute(&params, &[], 4096),
                    pool.execute(&params, &[], 4096)
                )
            })
            .await
            .unwrap();
            for result in [first, second] {
                pids.insert(pid(result));
            }
        }
        pool.shutdown().await;
        assert!(
            pids.len() >= 3,
            "expected both workers and at least one replacement"
        );
    }

    #[tokio::test]
    #[ignore = "requires ZAP_TEST_PHP_CGI"]
    async fn pool_scales_with_demand_and_retires_only_idle_workers() {
        let settings = PhpPool {
            executable: std::env::var_os("ZAP_TEST_PHP_CGI").unwrap().into(),
            ini: None,
            workers: 1,
            max_workers: Some(3),
            idle_timeout_seconds: 1,
            max_requests: 500,
        };
        let (_root, params) = fixture("<?php usleep(1500000); echo getmypid();");
        let pool = Pool::start(&settings).await.unwrap();
        let run = || pool.execute(&params, &[], 4096);
        let baseline = pid(run().await);
        let (a, b, c, d) = timeout(Duration::from_secs(15), async {
            tokio::join!(run(), run(), run(), run())
        })
        .await
        .unwrap();
        let pids = HashSet::from([pid(a), pid(b), pid(c), pid(d)]);
        assert_eq!(pids.len(), 3);
        assert!(pids.contains(&baseline));
        timeout(Duration::from_secs(5), async {
            let mut tasks = pool.supervisors.lock().await;
            while tasks.len() > 1 {
                tasks.join_next().await.unwrap().unwrap();
            }
        })
        .await
        .expect("extra workers should retire");
        assert_eq!(pid(run().await), baseline);
        let (a, b) = tokio::join!(run(), run());
        assert_ne!(pid(a), pid(b));
        pool.shutdown().await;
    }
}
