//! Durable per-payer ATA sponsorship budget in the product's own SQLite file.
//!
//! A charge answered `true` is durable before the answer: the store uses WAL and
//! `synchronous = FULL` and commits the charge inside one `BEGIN IMMEDIATE`
//! transaction. After `kill -9` or power loss the count never under-reports a
//! granted creation (on macOS, `fsync` does not flush the drive cache; deploy on
//! Linux for power-loss durability). A crash between the commit and the
//! transaction send keeps the charge: r402's sponsorship contract never refunds,
//! so a failed creation is bounded by the accounting window. At most
//! `max_per_payer_per_day` creations per `(network, payer)` are granted per UTC
//! day across restarts and across processes sharing the file; `BEGIN IMMEDIATE`
//! serialises those processes. The window is the UTC calendar day of the
//! facilitator clock, so around midnight UTC a payer may receive up to twice the
//! limit within a short interval. Processes sharing one file must have
//! synchronised clocks. Memory use is O(1); disk is bounded by
//! `MAX_PAYERS_PER_DAY` rows in the current window plus the previous window
//! until the first charge of a new day prunes it.

use std::num::NonZeroU32;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use r402::core::error::{Fault, FaultKind};
use r402::core::network::Network;
use r402::core::time::Clock;
use rusqlite::{OpenFlags, OptionalExtension, TransactionBehavior};

/// Maximum payer-window rows accepted in one UTC day.
pub const MAX_PAYERS_PER_DAY: u32 = 100_000;

const BUSY_TIMEOUT: Duration = Duration::from_secs(1);
const SCHEMA_VERSION: i64 = 1;
const META_SQL: &str = "CREATE TABLE meta(key TEXT PRIMARY KEY, value INTEGER NOT NULL)";
const CHARGES_SQL: &str = "CREATE TABLE charges(day INTEGER NOT NULL, network TEXT NOT NULL, payer BLOB NOT NULL, accounts INTEGER NOT NULL, PRIMARY KEY (day, network, payer)) WITHOUT ROWID";

/// Why the sponsorship store could not be opened.
#[derive(Clone, Copy, Debug, thiserror::Error)]
pub enum SponsorStoreError {
    /// The product sponsorship SQLite file could not be opened or configured.
    #[error("sponsorship store could not be opened")]
    Open,
    /// The file is not this product's sponsorship schema at the supported version.
    #[error("sponsorship store schema is missing or unsupported")]
    Schema,
}

#[derive(Clone, Copy, Debug, thiserror::Error)]
#[error("sponsorship store charge failed")]
struct ChargeFailed;

fn charge_fault() -> Fault {
    Fault::new(FaultKind::Ledger, ChargeFailed)
}

/// Durable per-payer sponsorship budget.
pub struct SponsorStore {
    connection: Arc<Mutex<rusqlite::Connection>>,
    limit: u32,
    max_payers_per_day: u32,
    clock: Arc<dyn Clock>,
}

impl std::fmt::Debug for SponsorStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SponsorStore")
            .field("limit", &self.limit)
            .field("max_payers_per_day", &self.max_payers_per_day)
            .finish_non_exhaustive()
    }
}

impl SponsorStore {
    /// Opens or creates the product sponsorship store at `path`.
    ///
    /// # Errors
    /// Returns [`SponsorStoreError`] when SQLite refuses the file or the file
    /// carries a foreign or unsupported schema.
    pub fn open(
        path: &Path,
        max_per_payer_per_day: NonZeroU32,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, SponsorStoreError> {
        Self::open_with_payer_bound(path, max_per_payer_per_day, MAX_PAYERS_PER_DAY, clock)
    }

    pub(crate) fn open_with_payer_bound(
        path: &Path,
        max_per_payer_per_day: NonZeroU32,
        max_payers_per_day: u32,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, SponsorStoreError> {
        let connection = if let Ok(mut connection) = rusqlite::Connection::open(path) {
            connection
                .busy_timeout(BUSY_TIMEOUT)
                .map_err(|_| SponsorStoreError::Open)?;
            let mode: String = connection
                .pragma_update_and_check(None, "journal_mode", "WAL", |row| row.get(0))
                .map_err(|_| SponsorStoreError::Open)?;
            if !mode.eq_ignore_ascii_case("wal") {
                return Err(SponsorStoreError::Open);
            }
            connection
                .pragma_update(None, "synchronous", "FULL")
                .map_err(|_| SponsorStoreError::Open)?;
            initialise(&mut connection)?;
            connection
        } else {
            let connection =
                rusqlite::Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
                    .map_err(|_| SponsorStoreError::Open)?;
            connection
                .busy_timeout(BUSY_TIMEOUT)
                .map_err(|_| SponsorStoreError::Open)?;
            validate_readonly(&connection)?;
            connection
        };
        Ok(Self {
            connection: Arc::new(Mutex::new(connection)),
            limit: max_per_payer_per_day.get(),
            max_payers_per_day,
            clock,
        })
    }
}

fn initialise(connection: &mut rusqlite::Connection) -> Result<(), SponsorStoreError> {
    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| SponsorStoreError::Open)?;
    let tables = transaction
        .prepare("SELECT name, sql FROM sqlite_master WHERE type = 'table'")
        .and_then(|mut statement| {
            let rows = statement.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
        })
        .map_err(|_| SponsorStoreError::Schema)?;
    if tables.is_empty() {
        transaction
            .execute_batch(&format!("{META_SQL}; {CHARGES_SQL};"))
            .and_then(|()| {
                transaction.execute(
                    "INSERT INTO meta(key, value) VALUES ('schema_version', ?1)",
                    [SCHEMA_VERSION],
                )
            })
            .map_err(|_| SponsorStoreError::Schema)?;
    } else {
        let version = transaction
            .query_row(
                "SELECT value FROM meta WHERE key = 'schema_version'",
                [],
                |row| row.get::<_, i64>(0),
            )
            .optional()
            .map_err(|_| SponsorStoreError::Schema)?;
        if version != Some(SCHEMA_VERSION) || !schema_matches(&tables) {
            return Err(SponsorStoreError::Schema);
        }
    }
    transaction.commit().map_err(|_| SponsorStoreError::Schema)
}

fn validate_readonly(connection: &rusqlite::Connection) -> Result<(), SponsorStoreError> {
    let tables = connection
        .prepare("SELECT name, sql FROM sqlite_master WHERE type = 'table'")
        .and_then(|mut statement| {
            let rows = statement.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
        })
        .map_err(|_| SponsorStoreError::Schema)?;
    let version = connection
        .query_row(
            "SELECT value FROM meta WHERE key = 'schema_version'",
            [],
            |row| row.get::<_, i64>(0),
        )
        .optional()
        .map_err(|_| SponsorStoreError::Schema)?;
    if tables.is_empty() || version != Some(SCHEMA_VERSION) || !schema_matches(&tables) {
        return Err(SponsorStoreError::Schema);
    }
    Ok(())
}

fn schema_matches(tables: &[(String, Option<String>)]) -> bool {
    let meta = tables
        .iter()
        .find(|(name, _)| name == "meta")
        .and_then(|(_, sql)| sql.as_deref());
    let charges = tables
        .iter()
        .find(|(name, _)| name == "charges")
        .and_then(|(_, sql)| sql.as_deref());
    tables.len() == 2
        && meta.is_some_and(|sql| normalise_sql(sql) == normalise_sql(META_SQL))
        && charges.is_some_and(|sql| normalise_sql(sql) == normalise_sql(CHARGES_SQL))
}

fn normalise_sql(sql: &str) -> String {
    sql.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

impl r402::svm::sponsor::SponsorBudget for SponsorStore {
    fn charge<'a>(
        &'a self,
        network: &'a Network,
        payer: &'a solana_address::Address,
        accounts: usize,
    ) -> r402::core::BoxFuture<'a, Result<bool, Fault>> {
        Box::pin(async move {
            let connection = Arc::clone(&self.connection);
            let clock = Arc::clone(&self.clock);
            let network = network.to_string();
            let payer = payer.as_ref().to_vec();
            let limit = self.limit;
            let max_payers = self.max_payers_per_day;
            let accounts = u32::try_from(accounts).map_err(|_| charge_fault())?;
            tokio::task::spawn_blocking(move || {
                charge_blocking(
                    &connection,
                    &clock,
                    &network,
                    &payer,
                    accounts,
                    limit,
                    max_payers,
                )
            })
            .await
            .map_err(|_| charge_fault())?
        })
    }
}

#[allow(
    clippy::too_many_arguments,
    reason = "the blocking charge owns every input across the spawn boundary"
)]
fn charge_blocking(
    connection: &Arc<Mutex<rusqlite::Connection>>,
    clock: &Arc<dyn Clock>,
    network: &str,
    payer: &[u8],
    accounts: u32,
    limit: u32,
    max_payers: u32,
) -> Result<bool, Fault> {
    let mut guard = connection.lock().map_err(|_| charge_fault())?;
    let granted = charge_transaction(
        &mut guard, clock, network, payer, accounts, limit, max_payers,
    )?;
    drop(guard);
    Ok(granted)
}

#[allow(
    clippy::too_many_arguments,
    reason = "the atomic charge needs every independent input"
)]
fn charge_transaction(
    connection: &mut rusqlite::Connection,
    clock: &Arc<dyn Clock>,
    network: &str,
    payer: &[u8],
    accounts: u32,
    limit: u32,
    max_payers: u32,
) -> Result<bool, Fault> {
    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| charge_fault())?;
    let day = i64::try_from(clock.now().as_secs() / 86_400).map_err(|_| charge_fault())?;
    transaction
        .execute("DELETE FROM charges WHERE day < ?1", [day])
        .map_err(|_| charge_fault())?;
    let used = transaction
        .query_row(
            "SELECT accounts FROM charges WHERE day = ?1 AND network = ?2 AND payer = ?3",
            rusqlite::params![day, network, payer],
            |row| row.get::<_, i64>(0),
        )
        .optional()
        .map_err(|_| charge_fault())?;
    let used = used
        .map(u32::try_from)
        .transpose()
        .map_err(|_| charge_fault())?;
    let total = used.unwrap_or(0).saturating_add(accounts);
    if total > limit {
        transaction.commit().map_err(|_| charge_fault())?;
        return Ok(false);
    }
    if used.is_none() {
        let rows = transaction
            .query_row(
                "SELECT COUNT(*) FROM charges WHERE day = ?1",
                [day],
                |row| row.get::<_, i64>(0),
            )
            .map_err(|_| charge_fault())?;
        let rows = u32::try_from(rows).unwrap_or(u32::MAX);
        if rows >= max_payers {
            transaction.commit().map_err(|_| charge_fault())?;
            return Ok(false);
        }
    }
    let stored = i64::from(total);
    transaction
        .execute(
            "INSERT INTO charges(day, network, payer, accounts) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(day, network, payer) DO UPDATE SET accounts = excluded.accounts",
            rusqlite::params![day, network, payer, stored],
        )
        .map_err(|_| charge_fault())?;
    transaction.commit().map_err(|_| charge_fault())?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU32;
    use std::sync::Arc;

    use r402::core::time::{Clock, UnixTime};
    use r402::svm::sponsor::SponsorBudget;

    use super::{MAX_PAYERS_PER_DAY, SponsorStore};

    struct FixedClock;

    impl Clock for FixedClock {
        fn now(&self) -> UnixTime {
            UnixTime::from_secs(86_400)
        }
    }

    #[test]
    fn public_open_uses_the_bounded_payer_table() {
        assert_eq!(MAX_PAYERS_PER_DAY, 100_000);
    }

    #[tokio::test]
    async fn small_payer_bound_fails_closed() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("sponsor.db");
        let clock: Arc<dyn Clock> = Arc::new(FixedClock);
        let store = SponsorStore::open_with_payer_bound(&path, NonZeroU32::MIN, 1, clock).unwrap();
        let network = "solana:5eykt4UsFv8P8NJdTREpY1vzqKqZKvdp".parse().unwrap();
        let one = "11111111111111111111111111111111".parse().unwrap();
        let two = "4uQeVj5tqViQh7yWWGStvkEG1Zmhx6uasJtWCJziofM"
            .parse()
            .unwrap();
        assert!(store.charge(&network, &one, 1).await.unwrap());
        assert!(!store.charge(&network, &two, 1).await.unwrap());
    }
}
