//! Durable ATA sponsorship budget tests.

#[cfg(test)]
mod tests {
    #![allow(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::indexing_slicing,
        clippy::missing_assert_message,
        clippy::too_many_lines,
        clippy::excessive_nesting,
        clippy::shadow_unrelated,
        clippy::items_after_statements,
        reason = "tests use concise panic-driven assertions and fixtures"
    )]
    use std::num::NonZeroU32;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use facilitator::sponsor::SponsorStore;
    use r402::core::network::Network;
    use r402::core::time::{Clock, UnixTime};
    use r402::svm::sponsor::SponsorBudget;
    use r402_testkit::time::ManualClock;
    use rusqlite::OptionalExtension as _;
    use solana_address::Address;

    fn fixture(
        _limit: u32,
        seconds: u64,
    ) -> (
        tempfile::TempDir,
        std::path::PathBuf,
        Arc<ManualClock>,
        Network,
        Address,
    ) {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("sponsor.db");
        let clock = Arc::new(ManualClock::new(UnixTime::from_secs(seconds)));
        let network = "solana:5eykt4UsFv8P8NJdTREpY1vzqKqZKvdp".parse().unwrap();
        (
            directory,
            path,
            clock,
            network,
            "11111111111111111111111111111111".parse().unwrap(),
        )
    }

    fn open(path: &std::path::Path, limit: u32, clock: Arc<ManualClock>) -> SponsorStore {
        let clock_trait: Arc<dyn Clock> = clock;
        SponsorStore::open(path, NonZeroU32::new(limit).unwrap(), clock_trait).unwrap()
    }

    #[tokio::test]
    async fn limit_payers_and_networks_are_enforced_independently() {
        let (_dir, path, clock, network, payer) = fixture(3, 86_400);
        let store = open(&path, 3, clock);
        assert!(store.charge(&network, &payer, 2).await.unwrap());
        assert!(!store.charge(&network, &payer, 2).await.unwrap());
        assert!(store.charge(&network, &payer, 1).await.unwrap());
        assert!(!store.charge(&network, &payer, 1).await.unwrap());
        let other_payer = "4uQeVj5tqViQh7yWWGStvkEG1Zmhx6uasJtWCJziofM"
            .parse()
            .unwrap();
        assert!(store.charge(&network, &other_payer, 1).await.unwrap());
        let other_network: Network = "solana:11111111111111111111111111111111".parse().unwrap();
        assert!(store.charge(&other_network, &payer, 1).await.unwrap());
        assert!(!store.charge(&network, &payer, 4).await.unwrap());
        assert!(!store.charge(&network, &other_payer, 4).await.unwrap());
    }

    #[tokio::test]
    async fn stored_schema_and_charge_rows_match_pre_split_literals() {
        let (_dir, path, clock, network, payer) = fixture(30, 86_400);
        let store = open(&path, 30, clock);
        assert!(store.charge(&network, &payer, 2).await.unwrap());
        drop(store);
        let connection = rusqlite::Connection::open(&path).unwrap();

        let mut statement = connection
            .prepare("SELECT type, name, tbl_name, sql FROM sqlite_master")
            .unwrap();
        let master = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<String>>(3)?,
                ))
            })
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(
            master,
            vec![
                (
                    "table".to_owned(),
                    "meta".to_owned(),
                    "meta".to_owned(),
                    Some(
                        "CREATE TABLE meta(key TEXT PRIMARY KEY, value INTEGER NOT NULL)"
                            .to_owned(),
                    ),
                ),
                (
                    "index".to_owned(),
                    "sqlite_autoindex_meta_1".to_owned(),
                    "meta".to_owned(),
                    None,
                ),
                (
                    "table".to_owned(),
                    "charges".to_owned(),
                    "charges".to_owned(),
                    Some(
                        "CREATE TABLE charges(day INTEGER NOT NULL, network TEXT NOT NULL, payer BLOB NOT NULL, accounts INTEGER NOT NULL, PRIMARY KEY (day, network, payer)) WITHOUT ROWID"
                            .to_owned(),
                    ),
                ),
            ]
        );

        let mut statement = connection
            .prepare("SELECT key, value, typeof(value) FROM meta")
            .unwrap();
        let meta = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(
            meta,
            vec![("schema_version".to_owned(), 1, "integer".to_owned(),)]
        );

        let mut statement = connection
            .prepare("SELECT day, network, hex(payer), typeof(payer), accounts, typeof(accounts) FROM charges")
            .unwrap();
        let charges = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, i64>(4)?,
                    row.get::<_, String>(5)?,
                ))
            })
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(
            charges,
            vec![(
                1,
                "solana:5eykt4UsFv8P8NJdTREpY1vzqKqZKvdp".to_owned(),
                "0000000000000000000000000000000000000000000000000000000000000000".to_owned(),
                "blob".to_owned(),
                2,
                "integer".to_owned(),
            )]
        );
    }

    #[tokio::test]
    async fn day_boundary_prunes_and_reopens_persist_counts() {
        let (_dir, path, clock, network, payer) = fixture(3, 86_399);
        {
            let store = open(&path, 3, Arc::clone(&clock));
            assert!(store.charge(&network, &payer, 3).await.unwrap());
            assert!(!store.charge(&network, &payer, 1).await.unwrap());
        }
        let reopened = open(&path, 3, Arc::clone(&clock));
        assert!(!reopened.charge(&network, &payer, 1).await.unwrap());
        clock.advance(Duration::from_secs(1));
        assert!(reopened.charge(&network, &payer, 1).await.unwrap());
        let connection = rusqlite::Connection::open(&path).unwrap();
        let rows: i64 = connection
            .query_row("SELECT COUNT(*) FROM charges", [], |row| row.get(0))
            .unwrap();
        assert_eq!(rows, 1);
    }

    #[tokio::test]
    async fn concurrent_charges_grant_exactly_the_limit() {
        let (_dir, path, clock, network, payer) = fixture(10, 86_400);
        let store = Arc::new(open(&path, 10, clock));
        let mut tasks = tokio::task::JoinSet::new();
        for _ in 0..64 {
            let store = Arc::clone(&store);
            let network = network.clone();
            tasks.spawn(async move { store.charge(&network, &payer, 1).await.unwrap() });
        }
        let mut granted = 0;
        while let Some(result) = tasks.join_next().await {
            granted += usize::from(result.unwrap());
        }
        assert_eq!(granted, 10);
    }

    #[tokio::test]
    async fn refused_files_fail_closed() {
        let directory = tempfile::tempdir().unwrap();
        let foreign = directory.path().join("foreign.db");
        std::fs::write(&foreign, b"not sqlite").unwrap();
        let clock: Arc<dyn Clock> = Arc::new(ManualClock::new(UnixTime::from_secs(86_400)));
        assert!(SponsorStore::open(&foreign, NonZeroU32::MIN, Arc::clone(&clock)).is_err());

        let versioned = directory.path().join("versioned.db");
        let store = SponsorStore::open(&versioned, NonZeroU32::MIN, Arc::clone(&clock)).unwrap();
        drop(store);
        let connection = rusqlite::Connection::open(&versioned).unwrap();
        connection
            .execute("UPDATE meta SET value = 2 WHERE key = 'schema_version'", [])
            .unwrap();
        drop(connection);
        assert!(SponsorStore::open(&versioned, NonZeroU32::MIN, Arc::clone(&clock)).is_err());

        let extended = directory.path().join("extended.db");
        let store = SponsorStore::open(&extended, NonZeroU32::MIN, Arc::clone(&clock)).unwrap();
        drop(store);
        let connection = rusqlite::Connection::open(&extended).unwrap();
        connection
            .execute("CREATE TABLE foreign_table(value INTEGER)", [])
            .unwrap();
        drop(connection);
        assert!(SponsorStore::open(&extended, NonZeroU32::MIN, Arc::clone(&clock)).is_ok());

        let missing = directory.path().join("missing.db");
        let store = SponsorStore::open(&missing, NonZeroU32::MIN, Arc::clone(&clock)).unwrap();
        drop(store);
        let connection = rusqlite::Connection::open(&missing).unwrap();
        connection.execute("DROP TABLE charges", []).unwrap();
        drop(connection);
        assert!(SponsorStore::open(&missing, NonZeroU32::MIN, clock).is_err());

        let readonly = directory.path().join("readonly.db");
        let clock: Arc<dyn Clock> = Arc::new(ManualClock::new(UnixTime::from_secs(86_400)));
        let store = SponsorStore::open(&readonly, NonZeroU32::MIN, Arc::clone(&clock)).unwrap();
        drop(store);
        set_readonly(&readonly);
        assert!(SponsorStore::open(&readonly, NonZeroU32::MIN, clock).is_err());
    }

    #[tokio::test]
    async fn locked_file_charge_fails_closed_without_a_grant() {
        let (_dir, path, clock, network, payer) = fixture(3, 86_400);
        let store = open(&path, 3, clock);
        let locker = rusqlite::Connection::open(&path).unwrap();
        locker.execute_batch("BEGIN EXCLUSIVE").unwrap();
        let started = Instant::now();
        assert!(store.charge(&network, &payer, 1).await.is_err());
        assert!(started.elapsed() >= Duration::from_millis(900));
        locker.execute_batch("ROLLBACK").unwrap();
        let stored: Option<i64> = locker
            .query_row(
                "SELECT accounts FROM charges WHERE network = ?1 AND payer = ?2",
                rusqlite::params![network.to_string(), payer.as_ref()],
                |row| row.get(0),
            )
            .optional()
            .unwrap();
        assert_eq!(stored, None);
    }

    #[test]
    fn open_does_not_wait_behind_an_active_writer() {
        let (_dir, path, clock, _network, _payer) = fixture(3, 86_400);
        drop(open(&path, 3, Arc::clone(&clock)));
        let writer = rusqlite::Connection::open(&path).unwrap();
        writer.execute_batch("BEGIN IMMEDIATE").unwrap();
        writer
            .execute(
                "UPDATE meta SET value = value WHERE key = 'schema_version'",
                [],
            )
            .unwrap();
        let clock_trait: Arc<dyn Clock> = clock;
        assert!(SponsorStore::open(&path, NonZeroU32::new(3).unwrap(), clock_trait).is_ok());
        writer.execute_batch("ROLLBACK").unwrap();
    }

    fn set_readonly(path: &std::path::Path) {
        use std::os::unix::fs::PermissionsExt as _;
        let mut permissions = std::fs::metadata(path).unwrap().permissions();
        permissions.set_mode(0o400);
        std::fs::set_permissions(path, permissions).unwrap();
    }

    fn child_executable() -> std::process::Command {
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command
            .arg("sponsorship_worker")
            .arg("--nocapture")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        command
    }

    #[tokio::test]
    async fn sponsorship_worker() {
        let Ok(spec) = std::env::var("FACILITATOR_SPONSOR_WORKER") else {
            return;
        };
        let parts = spec.split('|').collect::<Vec<_>>();
        let (mode, path, limit, attempts) = (
            parts[0],
            std::path::PathBuf::from(parts[1]),
            parts[2].parse::<u32>().unwrap(),
            parts[3].parse::<usize>().unwrap(),
        );
        let clock: Arc<dyn Clock> = Arc::new(ManualClock::new(UnixTime::from_secs(86_400)));
        let store = SponsorStore::open(&path, NonZeroU32::new(limit).unwrap(), clock).unwrap();
        let network: Network = "solana:5eykt4UsFv8P8NJdTREpY1vzqKqZKvdp".parse().unwrap();
        let payer: Address = "11111111111111111111111111111111".parse().unwrap();
        if mode == "loop" {
            let mut granted = 0usize;
            loop {
                if store.charge(&network, &payer, 1).await.unwrap() {
                    granted += 1;
                    println!("granted {granted}");
                    use std::io::Write as _;
                    std::io::stdout().flush().unwrap();
                }
            }
        }
        for _ in 0..attempts {
            if store.charge(&network, &payer, 1).await.unwrap() {
                println!("granted");
                use std::io::Write as _;
                std::io::stdout().flush().unwrap();
            }
        }
    }

    #[test]
    fn two_processes_share_one_durable_window() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("sponsor.db");
        let clock: Arc<dyn Clock> = Arc::new(ManualClock::new(UnixTime::from_secs(86_400)));
        drop(SponsorStore::open(&path, NonZeroU32::new(30).unwrap(), clock).unwrap());
        let mut children = Vec::new();
        for _ in 0..2 {
            let mut command = child_executable();
            command.env(
                "FACILITATOR_SPONSOR_WORKER",
                format!("bounded|{}|30|50", path.display()),
            );
            children.push(command.spawn().unwrap());
        }
        let mut output = String::new();
        for child in children {
            let waited = child.wait_with_output().unwrap();
            assert!(
                waited.status.success(),
                "{}",
                String::from_utf8_lossy(&waited.stderr)
            );
            output.push_str(&String::from_utf8(waited.stdout).unwrap());
        }
        let granted = output
            .lines()
            .filter(|line| line.starts_with("granted"))
            .count();
        assert_eq!(granted, 30, "{output}");
    }

    #[tokio::test]
    async fn sigkill_never_underreports_a_printed_grant() {
        use std::io::{BufRead as _, BufReader, Read as _};

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("sponsor.db");
        let mut command = child_executable();
        command.env(
            "FACILITATOR_SPONSOR_WORKER",
            format!("loop|{}|1000000|0", path.display()),
        );
        let mut child = command.spawn().unwrap();
        let stdout = child.stdout.take().unwrap();
        let mut reader = BufReader::new(stdout);
        let mut printed = 0usize;
        let mut line = String::new();
        while printed < 20 {
            line.clear();
            if reader.read_line(&mut line).unwrap() == 0 {
                break;
            }
            if line.starts_with("granted") {
                printed += 1;
            }
        }
        assert!(printed >= 20);
        child.kill().unwrap();
        let status = child.wait().unwrap();
        assert!(!status.success());
        let mut rest = String::new();
        reader.read_to_string(&mut rest).unwrap();
        printed += rest
            .lines()
            .filter(|line| line.starts_with("granted"))
            .count();

        let connection = rusqlite::Connection::open(&path).unwrap();
        let integrity: String = connection
            .query_row("PRAGMA integrity_check", [], |row| row.get(0))
            .unwrap();
        assert_eq!(integrity, "ok");
        let stored: i64 = connection
            .query_row(
                "SELECT COALESCE(SUM(accounts), 0) FROM charges",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let printed = i64::try_from(printed).unwrap();
        assert!(
            stored == printed || stored == printed + 1,
            "stored={stored} printed={printed}"
        );
        let clock: Arc<dyn Clock> = Arc::new(ManualClock::new(UnixTime::from_secs(86_400)));
        let store = SponsorStore::open(&path, NonZeroU32::new(1_000_000).unwrap(), clock).unwrap();
        let network: Network = "solana:5eykt4UsFv8P8NJdTREpY1vzqKqZKvdp".parse().unwrap();
        let payer: Address = "11111111111111111111111111111111".parse().unwrap();
        assert!(store.charge(&network, &payer, 1).await.unwrap());
        let continued: i64 = connection
            .query_row(
                "SELECT COALESCE(SUM(accounts), 0) FROM charges",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(continued, stored + 1);
    }
}
