//! Shared process-level chain-test harness.

#![allow(
    dead_code,
    unreachable_pub,
    clippy::print_stdout,
    clippy::print_stderr,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::panic_in_result_fn,
    clippy::indexing_slicing,
    clippy::missing_assert_message,
    clippy::shadow_unrelated,
    clippy::too_many_lines,
    clippy::cognitive_complexity,
    clippy::excessive_nesting,
    clippy::struct_excessive_bools,
    clippy::items_after_statements,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::unused_async,
    reason = "process chain tests use concise panic-driven fixtures and evidence output"
)]

pub mod evm;
pub mod svm;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use sha2::Digest as _;
use tempfile::TempDir;

pub const EVM_ANVIL_PORT: u16 = 18_650;
pub const EVM_API_PORT: u16 = 18_651;
pub const EVM_METRICS_PORT: u16 = 18_652;
pub const EVM_SELLER_PORT: u16 = 18_653;
pub const EVM_SECOND_ANVIL_PORT: u16 = 18_654;
pub const EVM_DELAYED_RPC_PORT: u16 = 18_655;

pub const CONTAINER_ANVIL_PORT: u16 = 18_656;
pub const CONTAINER_CADDY_HTTP_PORT: u16 = 18_657;
pub const CONTAINER_CADDY_HTTPS_PORT: u16 = 18_658;
pub const CONTAINER_METRICS_PORT: u16 = 18_659;

pub const SVM_API_PORT: u16 = 18_660;
pub const SVM_METRICS_PORT: u16 = 18_661;
pub const SVM_FAILOVER_FORWARDER_PORT: u16 = 18_663;

// solana-test-validator also binds RPC port + 1 (pubsub) and the faucet,
// gossip and dynamic ports it is given. The upstream x402 e2e driver
// (e2e/upstream.sh) uses the whole 18650-18699 window and must not run
// concurrently with these process-level tests.
const fn validator_port(port: u16) -> bool {
    port == svm::RPC_PORT
        || port == svm::RPC_PORT + 1
        || port == svm::FAUCET_PORT
        || port == svm::GOSSIP_PORT
        || (port >= 18_670 && port <= 18_699)
}

const fn not_validator_port(port: u16) {
    assert!(
        !validator_port(port),
        "process test port collides with solana-test-validator"
    );
}

const _: () = {
    not_validator_port(EVM_ANVIL_PORT);
    not_validator_port(EVM_API_PORT);
    not_validator_port(EVM_METRICS_PORT);
    not_validator_port(EVM_SELLER_PORT);
    not_validator_port(EVM_SECOND_ANVIL_PORT);
    not_validator_port(EVM_DELAYED_RPC_PORT);
    not_validator_port(CONTAINER_ANVIL_PORT);
    not_validator_port(CONTAINER_CADDY_HTTP_PORT);
    not_validator_port(CONTAINER_CADDY_HTTPS_PORT);
    not_validator_port(CONTAINER_METRICS_PORT);
    not_validator_port(SVM_API_PORT);
    not_validator_port(SVM_METRICS_PORT);
    not_validator_port(svm::SELLER_PORT);
    not_validator_port(SVM_FAILOVER_FORWARDER_PORT);
};

pub fn chains_required() -> bool {
    std::env::var("FACILITATOR_REQUIRE_CHAINS").ok().as_deref() == Some("1")
}

pub fn skip_or_fail(reason: &str) -> bool {
    assert!(!chains_required(), "required chain tool missing: {reason}");
    println!("skipped: {reason}");
    false
}

pub fn sha256_hex(text: &str) -> String {
    let digest = sha2::Sha256::digest(text.as_bytes());
    hex::encode(digest)
}

pub fn write_file_mode(path: &Path, text: &str, mode: u32) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, text).unwrap();
    set_file_mode(path, mode);
}

#[cfg(unix)]
pub fn set_file_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt as _;

    let mut permissions = fs::metadata(path).unwrap().permissions();
    permissions.set_mode(mode);
    fs::set_permissions(path, permissions).unwrap();
}

#[cfg(not(unix))]
pub fn set_file_mode(_path: &Path, _mode: u32) {}

pub struct FacilitatorProcess {
    child: Child,
    pub stderr_path: PathBuf,
    pub api_url: String,
    pub metrics_url: String,
}

impl FacilitatorProcess {
    pub fn spawn(
        config: &Path,
        stderr_path: &Path,
        api_port: u16,
        metrics_port: u16,
        dev: bool,
        envs: &[(&str, &str)],
    ) -> Self {
        let stderr = fs::File::create(stderr_path).unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_facilitator"));
        command
            .arg("serve")
            .arg("--config")
            .arg(config)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(stderr));
        if dev {
            command.arg("--dev");
        }
        for (name, value) in envs {
            command.env(name, value);
        }
        let child = command.spawn().unwrap();
        Self {
            child,
            stderr_path: stderr_path.to_owned(),
            api_url: format!("http://127.0.0.1:{api_port}"),
            metrics_url: format!("http://127.0.0.1:{metrics_port}"),
        }
    }

    pub fn id(&self) -> u32 {
        self.child.id()
    }

    pub async fn wait_ready(&mut self) {
        let client = reqwest::Client::builder()
            .http1_only()
            .no_proxy()
            .build()
            .unwrap();
        for _ in 0..200 {
            if let Some(status) = self.child.try_wait().unwrap() {
                panic!(
                    "facilitator exited before readiness with {status}; stderr {}\n{}",
                    self.stderr_path.display(),
                    fs::read_to_string(&self.stderr_path).unwrap_or_default()
                );
            }
            if let Ok(response) = client.get(format!("{}/healthz", self.api_url)).send().await
                && response.status().is_success()
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!(
            "facilitator did not become ready; stderr {}",
            self.stderr_path.display()
        );
    }

    pub async fn terminate(&mut self) -> ExitStatus {
        let status = Command::new("kill")
            .arg("-TERM")
            .arg(self.child.id().to_string())
            .status()
            .unwrap();
        assert!(status.success());
        self.wait_exit(Duration::from_secs(15)).await
    }

    pub fn kill9(&mut self) {
        self.child.kill().unwrap();
    }

    pub async fn wait_exit(&mut self, timeout: Duration) -> ExitStatus {
        let started = Instant::now();
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status;
            }
            assert!(started.elapsed() < timeout, "process did not exit in time");
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    pub fn stderr(&self) -> String {
        fs::read_to_string(&self.stderr_path).unwrap_or_else(|error| {
            panic!(
                "cannot read facilitator stderr {}: {error}",
                self.stderr_path.display()
            )
        })
    }
}

impl Drop for FacilitatorProcess {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            drop(self.child.kill());
        }
        drop(self.child.wait());
    }
}

#[derive(Clone, Debug)]
pub struct LedgerRow {
    pub key: String,
    pub state: i64,
    pub tx: Option<String>,
    pub claimant: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LedgerCounts {
    pub reserved: usize,
    pub pending: usize,
    pub settled: usize,
}

impl LedgerCounts {
    pub fn total(self) -> usize {
        self.reserved + self.pending + self.settled
    }
}

pub fn ledger_rows(path: &Path) -> Vec<LedgerRow> {
    let connection = rusqlite::Connection::open_with_flags(
        path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .unwrap();
    connection.busy_timeout(Duration::from_secs(2)).unwrap();
    let mut statement = connection
        .prepare("SELECT key, state, tx, claimant FROM settlements ORDER BY key")
        .unwrap();
    let rows = statement
        .query_map([], |row| {
            Ok(LedgerRow {
                key: row.get(0)?,
                state: row.get(1)?,
                tx: row.get(2)?,
                claimant: row.get(3)?,
            })
        })
        .unwrap();
    rows.collect::<Result<Vec<_>, _>>().unwrap()
}

pub fn ledger_counts(path: &Path) -> LedgerCounts {
    let mut counts = LedgerCounts::default();
    for row in ledger_rows(path) {
        match row.state {
            0 => counts.reserved += 1,
            1 => counts.pending += 1,
            2 => counts.settled += 1,
            state => panic!("unknown ledger state {state}"),
        }
    }
    counts
}

pub fn integrity_check(path: &Path) -> String {
    let connection = rusqlite::Connection::open_with_flags(
        path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .unwrap();
    connection
        .query_row("PRAGMA integrity_check", [], |row| row.get(0))
        .unwrap()
}

pub async fn wait_until(timeout: Duration, description: &str, mut condition: impl FnMut() -> bool) {
    let started = Instant::now();
    while !condition() {
        assert!(
            started.elapsed() < timeout,
            "timed out waiting for {description}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

pub async fn get_text(url: &str) -> (reqwest::StatusCode, String) {
    let client = reqwest::Client::builder()
        .http1_only()
        .no_proxy()
        .pool_max_idle_per_host(0)
        .build()
        .unwrap();
    let mut last = None;
    for _ in 0..20 {
        match client.get(url).send().await {
            Ok(response) => {
                let status = response.status();
                match response.text().await {
                    Ok(body) => return (status, body),
                    Err(error) => last = Some(error),
                }
            }
            Err(error) => last = Some(error),
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("GET {url} failed: {last:?}");
}

pub fn tempdir() -> TempDir {
    TempDir::new().unwrap()
}
