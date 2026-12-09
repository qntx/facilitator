//! Native sponsorship budget store over one SQLite file.

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub use facilitator_core::sponsor::{MAX_PAYERS_PER_DAY, SponsorStoreError};
use r402::core::BoxFuture;
use r402::core::error::Fault;
use r402::core::network::Network;
use r402::core::time::Clock;
use r402_ledger_sql::{Access, Connection, StorageFault, Value};
use rusqlite::{ErrorCode, MAIN_DB, params_from_iter};

const BUSY_TIMEOUT: Duration = Duration::from_secs(1);

const fn fault(error: &rusqlite::Error) -> StorageFault {
    match error {
        rusqlite::Error::SqliteFailure(error, _) | rusqlite::Error::SqlInputError { error, .. } => {
            match error.code {
                ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked => StorageFault::Busy,
                ErrorCode::ReadOnly => StorageFault::ReadOnly,
                ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase => StorageFault::Corrupt,
                ErrorCode::DiskFull => StorageFault::DiskFull,
                ErrorCode::CannotOpen | ErrorCode::PermissionDenied => StorageFault::CannotOpen,
                ErrorCode::SystemIoFailure => StorageFault::Io,
                _ => StorageFault::Other,
            }
        }
        rusqlite::Error::FromSqlConversionFailure(..)
        | rusqlite::Error::IntegralValueOutOfRange(..)
        | rusqlite::Error::Utf8Error(..)
        | rusqlite::Error::InvalidColumnType(..)
        | rusqlite::Error::QueryReturnedNoRows => StorageFault::Malformed,
        _ => StorageFault::Other,
    }
}

fn parameters(params: &[Value<'_>]) -> Vec<rusqlite::types::Value> {
    params
        .iter()
        .map(|value| match value {
            Value::Null => rusqlite::types::Value::Null,
            Value::Integer(value) => rusqlite::types::Value::Integer(*value),
            Value::Text(value) => rusqlite::types::Value::Text((*value).to_owned()),
        })
        .collect()
}

struct NativeConnection {
    conn: rusqlite::Connection,
}

impl Connection for NativeConnection {
    fn execute(&mut self, sql: &str, params: &[Value<'_>]) -> Result<usize, StorageFault> {
        let params = parameters(params);
        self.conn
            .execute(sql, params_from_iter(params.iter()))
            .map_err(|error| fault(&error))
    }

    fn query(
        &mut self,
        sql: &str,
        params: &[Value<'_>],
    ) -> Result<Vec<Vec<Option<String>>>, StorageFault> {
        let params = parameters(params);
        let mut statement = self.conn.prepare(sql).map_err(|error| fault(&error))?;
        let columns = statement.column_count();
        let rows = statement
            .query_map(params_from_iter(params.iter()), |row| {
                let mut values = Vec::with_capacity(columns);
                for index in 0..columns {
                    values.push(row.get(index)?);
                }
                Ok(values)
            })
            .map_err(|error| fault(&error))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| fault(&error))?;
        Ok(rows)
    }

    fn transaction<T>(
        &mut self,
        access: Access,
        body: impl FnOnce(&mut Self) -> Result<T, StorageFault>,
    ) -> Result<T, StorageFault> {
        self.conn
            .execute_batch(match access {
                Access::Write => "BEGIN IMMEDIATE",
                Access::Read => "BEGIN DEFERRED",
            })
            .map_err(|error| fault(&error))?;
        match body(self) {
            Ok(answer) => {
                if let Err(error) = self.conn.execute_batch("COMMIT") {
                    drop(self.conn.execute_batch("ROLLBACK"));
                    return Err(fault(&error));
                }
                Ok(answer)
            }
            Err(error) => {
                drop(self.conn.execute_batch("ROLLBACK"));
                Err(error)
            }
        }
    }

    fn schema_version(&mut self) -> Result<i32, StorageFault> {
        self.conn
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .map_err(|error| fault(&error))
    }

    fn set_schema_version(&mut self, version: i32) -> Result<(), StorageFault> {
        self.conn
            .pragma_update(None, "user_version", version)
            .map_err(|error| fault(&error))
    }
}

/// The native durable sponsorship budget store.
pub struct SponsorStore {
    connection: Arc<Mutex<NativeConnection>>,
    clock: Arc<dyn Clock>,
    limits: facilitator_core::sponsor::SponsorLimits,
}

#[derive(Clone, Copy)]
struct StoreLimits {
    per_payer: u32,
    payers_per_day: u32,
}

impl std::fmt::Debug for StoreLimits {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoreLimits")
            .field("per_payer", &self.per_payer)
            .field("payers_per_day", &self.payers_per_day)
            .finish()
    }
}

impl std::fmt::Debug for SponsorStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let limits = StoreLimits {
            per_payer: self.limits.per_payer,
            payers_per_day: self.limits.payers_per_day,
        };
        f.debug_struct("SponsorStore")
            .field("limits", &limits)
            .finish_non_exhaustive()
    }
}

impl SponsorStore {
    /// Opens or creates the store.
    ///
    /// # Errors
    /// Returns [`SponsorStoreError`] when SQLite cannot be configured or the
    /// schema is absent, wrong or unsupported.
    pub fn open(
        path: &Path,
        max_per_payer_per_day: std::num::NonZeroU32,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, SponsorStoreError> {
        Self::open_with_payer_bound(path, max_per_payer_per_day, MAX_PAYERS_PER_DAY, clock)
    }

    pub(crate) fn open_with_payer_bound(
        path: &Path,
        max_per_payer_per_day: std::num::NonZeroU32,
        max_payers_per_day: u32,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, SponsorStoreError> {
        let limits = facilitator_core::sponsor::SponsorLimits {
            per_payer: max_per_payer_per_day.get(),
            payers_per_day: max_payers_per_day,
        };
        let conn = rusqlite::Connection::open(path).map_err(|_| SponsorStoreError::Open)?;
        if conn
            .is_readonly(MAIN_DB)
            .map_err(|_| SponsorStoreError::Open)?
        {
            return Err(SponsorStoreError::Open);
        }
        conn.busy_timeout(BUSY_TIMEOUT)
            .map_err(|_| SponsorStoreError::Open)?;
        let mode: String = conn
            .pragma_update_and_check(None, "journal_mode", "WAL", |row| row.get(0))
            .map_err(|_| SponsorStoreError::Open)?;
        if !mode.eq_ignore_ascii_case("wal") {
            return Err(SponsorStoreError::Open);
        }
        conn.pragma_update(None, "synchronous", "FULL")
            .map_err(|_| SponsorStoreError::Open)?;
        conn.pragma_update(None, "fullfsync", "ON")
            .map_err(|_| SponsorStoreError::Open)?;
        let mut connection = NativeConnection { conn };
        facilitator_core::sponsor::initialise(&mut connection)?;
        Ok(Self {
            connection: Arc::new(Mutex::new(connection)),
            clock,
            limits,
        })
    }
}

impl r402::svm::sponsor::SponsorBudget for SponsorStore {
    fn charge<'a>(
        &'a self,
        network: &'a Network,
        payer: &'a solana_address::Address,
        accounts: usize,
    ) -> BoxFuture<'a, Result<bool, Fault>> {
        Box::pin(async move {
            let connection = Arc::clone(&self.connection);
            let clock = Arc::clone(&self.clock);
            let limits = self.limits;
            let network = network.clone();
            let payer = *payer;
            tokio::task::spawn_blocking(move || {
                let mut guard = connection.lock().map_err(|_| poisoned_fault())?;
                facilitator_core::sponsor::charge(
                    &mut *guard,
                    clock.as_ref(),
                    limits,
                    &network,
                    &payer,
                    accounts,
                )
            })
            .await
            .map_err(|_| join_fault())?
        })
    }
}

#[derive(Clone, Copy, Debug, thiserror::Error)]
#[error("sponsorship store lock is poisoned")]
struct Poisoned;

fn poisoned_fault() -> Fault {
    Fault::new(r402::core::error::FaultKind::Ledger, Poisoned)
}

#[derive(Clone, Copy, Debug, thiserror::Error)]
#[error("sponsorship store task failed")]
struct JoinFailed;

fn join_fault() -> Fault {
    Fault::new(r402::core::error::FaultKind::Task, JoinFailed)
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
