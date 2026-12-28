//! Each worker owns a php-cgi process and advertises one available slot.
use crate::{config::PhpPool, fastcgi};
use std::{
    collections::BTreeMap,
    io,
    net::{Ipv4Addr, SocketAddr},
    process::Stdio,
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
    available: Mutex<mpsc::Receiver<Slot>>,
    supervisors: Mutex<JoinSet<()>>,
}

struct Slot {
    address: SocketAddr,
    finished: oneshot::Sender<bool>,
}

struct Worker {
    child: Child,
    address: SocketAddr,
}

impl Pool {
    pub async fn start(settings: &PhpPool) -> io::Result<Self> {
        let (ready, available) = mpsc::channel(settings.workers);
        let mut supervisors = JoinSet::new();
        for id in 0..settings.workers {
            let worker = Worker::start(settings).await?;
            supervisors.spawn(supervise(id, settings.clone(), worker, ready.clone()));
        }
        Ok(Self {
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
        loop {
            let slot = self
                .available
                .lock()
                .await
                .recv()
                .await
                .ok_or(fastcgi::Error::Unavailable)?;
            if slot.finished.is_closed() {
                continue;
            }
            let result = fastcgi::execute(slot.address, params, body, limit).await;
            // A dropped sender (including a timeout) retires the worker. Only
            // a failed connect is safe to retry before sending a request.
            let _ = slot.finished.send(result.is_ok());
            if !matches!(result, Err(fastcgi::Error::Connect(_))) {
                return result;
            }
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
        // php-cgi binds its own socket. Release the temporary reservation just
        // before spawning and wait for the listener before advertising it.
        let reservation = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let address = reservation.local_addr()?;
        drop(reservation);
        let mut child = Command::new(&settings.executable)
            .arg("-b")
            .arg(address.to_string())
            .env("PHP_FCGI_MAX_REQUESTS", "0")
            .env_remove("PHP_FCGI_CHILDREN")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .kill_on_drop(true)
            .spawn()?;
        let check = async {
            loop {
                if let Some(status) = child.try_wait()? {
                    return Err(io::Error::other(format!(
                        "php-cgi exited during startup: {status}"
                    )));
                }
                if TcpStream::connect(address).await.is_ok() {
                    return Ok(());
                }
                sleep(Duration::from_millis(25)).await;
            }
        };
        timeout(STARTUP_TIMEOUT, check).await??;
        Ok(Self { child, address })
    }
}

async fn supervise(id: usize, settings: PhpPool, mut worker: Worker, ready: mpsc::Sender<Slot>) {
    // Spread the first retirements across the request budget so a busy pool
    // doesn't lose all its capacity at once. Later workers get the full limit.
    let mut budget = settings.max_requests - (settings.max_requests / settings.workers) * id;
    loop {
        info!(id, pid = ?worker.child.id(), address = %worker.address, "PHP worker ready");
        let mut completed = 0;
        let serve = async {
            while completed < budget {
                let (finished, result) = oneshot::channel();
                if ready
                    .send(Slot {
                        address: worker.address,
                        finished,
                    })
                    .await
                    .is_err()
                {
                    break;
                }
                if result.await != Ok(true) {
                    break;
                }
                completed += 1;
            }
        };
        tokio::select! {
            _ = ready.closed() => {}
            status = worker.child.wait() => warn!(id, ?status, "PHP worker exited"),
            _ = serve => {}
        }
        if worker.child.id().is_some()
            && let Err(error) = worker.child.kill().await
        {
            warn!(id, %error, "could not stop PHP worker");
        }
        if ready.is_closed() {
            return;
        }
        if completed < budget {
            sleep(RESTART_DELAY).await;
        } else {
            info!(id, completed, "Recycling PHP worker");
        }
        budget = settings.max_requests;
        loop {
            tokio::select! {
                _ = ready.closed() => return,
                replacement = Worker::start(&settings) => match replacement {
                    Ok(next) => {
                        worker = next;
                        break;
                    }
                    Err(error) => {
                        warn!(id, %error, "PHP worker restart failed");
                        sleep(RESTART_DELAY).await;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[tokio::test]
    #[ignore = "requires ZAP_TEST_PHP_CGI"]
    async fn workers_share_requests_and_recycle() {
        let executable = std::env::var_os("ZAP_TEST_PHP_CGI").expect("set ZAP_TEST_PHP_CGI");
        let settings = PhpPool {
            executable: executable.into(),
            workers: 2,
            max_requests: 2,
        };
        let root = tempfile::tempdir().unwrap();
        let script = root.path().join("worker.php");
        std::fs::write(&script, "<?php echo getmypid();").unwrap();
        let params = BTreeMap::from([
            (
                "SCRIPT_FILENAME".into(),
                script.to_string_lossy().into_owned(),
            ),
            ("SCRIPT_NAME".into(), "/worker.php".into()),
            ("REQUEST_METHOD".into(), "GET".into()),
            ("REDIRECT_STATUS".into(), "200".into()),
        ]);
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
                let response = result.unwrap();
                let output = std::str::from_utf8(&response.stdout).unwrap();
                let pid = output
                    .split_once("\r\n\r\n")
                    .unwrap()
                    .1
                    .trim()
                    .parse::<u32>()
                    .unwrap();
                pids.insert(pid);
            }
        }
        pool.shutdown().await;
        assert!(
            pids.len() >= 3,
            "expected both workers and at least one replacement"
        );
    }
}
