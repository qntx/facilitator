//! Durable per-payer ATA sponsorship budget logic over a synchronous SQL seam.
//!
//! A charge answered `true` is durable before the answer when the embedding
//! connection provides SQLite WAL and `synchronous = FULL` durability. After
//! process or power loss the count never under-reports a granted creation. A
//! crash between the commit and the transaction send keeps the charge: r402's
//! sponsorship contract never refunds, so a failed creation is bounded by the
//! accounting window. At most `max_per_payer_per_day` creations per
//! `(network, payer)` are granted per UTC day across users sharing the file;
//! write transactions serialise those users. The window is the UTC calendar
//! day of the facilitator clock. Memory use is O(1); disk is bounded by
//! `MAX_PAYERS_PER_DAY` rows in the current window plus the previous window
//! until the first charge of a new day prunes it.

use r402::core::error::{Fault, FaultKind};
use r402::core::network::Network;
use r402::core::time::Clock;
use r402_ledger_sql::{Access, Connection, StorageFault, Value};

/// Maximum payer-window rows accepted in one UTC day.
pub const MAX_PAYERS_PER_DAY: u32 = 100_000;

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

/// Sponsorship budget limits applied by `charge`.
#[derive(Clone, Copy, Debug)]
pub struct SponsorLimits {
    /// Maximum sponsored accounts for one payer in one UTC day.
    pub per_payer: u32,
    /// Maximum distinct payer rows accepted in one UTC day.
    pub payers_per_day: u32,
}

#[derive(Clone, Copy, Debug, thiserror::Error)]
#[error("sponsorship store charge failed")]
struct ChargeFailed;

fn charge_fault() -> Fault {
    Fault::new(FaultKind::Ledger, ChargeFailed)
}

/// Creates or strictly checks the sponsorship schema.
///
/// Only tables named `meta` and `charges` are owned by this store. When neither
/// exists they are created, even beside unrelated tables; when both exist their
/// stored SQL and schema version must match exactly. One missing table, altered
/// SQL or another version is a schema error. Unrelated tables are ignored.
///
/// # Errors
/// Returns [`SponsorStoreError`] when storage fails or the schema does not
/// match the supported shape exactly.
pub fn initialise<C: Connection>(conn: &mut C) -> Result<(), SponsorStoreError> {
    let existing = conn
        .transaction(Access::Read, schema_state)
        .map_err(initialise_fault)?;
    if let Some(valid) = existing {
        return if valid {
            Ok(())
        } else {
            Err(SponsorStoreError::Schema)
        };
    }
    let valid = conn
        .transaction(Access::Write, |conn| {
            if let Some(valid) = schema_state(conn)? {
                return Ok(valid);
            }
            conn.execute(META_SQL, &[])?;
            conn.execute(CHARGES_SQL, &[])?;
            conn.execute(
                "INSERT INTO meta(key, value) VALUES ('schema_version', ?)",
                &[Value::Integer(SCHEMA_VERSION)],
            )?;
            Ok(true)
        })
        .map_err(initialise_fault)?;
    if valid {
        Ok(())
    } else {
        Err(SponsorStoreError::Schema)
    }
}

fn schema_state<C: Connection>(conn: &mut C) -> Result<Option<bool>, StorageFault> {
    let tables = conn.query(
        "SELECT name, sql FROM sqlite_master WHERE type = 'table' AND name IN ('meta', 'charges')",
        &[],
    )?;
    if tables.is_empty() {
        return Ok(None);
    }
    validate_schema(conn, &tables).map(Some)
}

fn validate_schema<C: Connection>(
    conn: &mut C,
    tables: &[Vec<Option<String>>],
) -> Result<bool, StorageFault> {
    if tables.len() != 2 {
        return Ok(false);
    }
    let rows = conn.query(
        "SELECT CAST(value AS TEXT) FROM meta WHERE key = 'schema_version'",
        &[],
    )?;
    let version = rows.first().and_then(|row| {
        row.first()
            .and_then(|value| value.as_deref())
            .and_then(|value| value.parse::<i64>().ok())
    });
    Ok(version == Some(SCHEMA_VERSION) && schema_matches(tables))
}

const fn initialise_fault(fault: StorageFault) -> SponsorStoreError {
    match fault {
        StorageFault::Busy
        | StorageFault::ReadOnly
        | StorageFault::CannotOpen
        | StorageFault::Io
        | StorageFault::DiskFull
        | StorageFault::QueueFull
        | StorageFault::WriterStopped => SponsorStoreError::Open,
        StorageFault::Corrupt
        | StorageFault::Malformed
        | StorageFault::Unstorable
        | StorageFault::TokensExhausted
        | StorageFault::Other => SponsorStoreError::Schema,
    }
}

fn schema_matches(tables: &[Vec<Option<String>>]) -> bool {
    let meta = table_sql(tables, "meta");
    let charges = table_sql(tables, "charges");
    meta.is_some_and(|sql| normalise_sql(sql) == normalise_sql(META_SQL))
        && charges.is_some_and(|sql| normalise_sql(sql) == normalise_sql(CHARGES_SQL))
}

fn table_sql<'a>(tables: &'a [Vec<Option<String>>], wanted: &str) -> Option<&'a str> {
    tables.iter().find_map(|row| {
        let name = row.first().and_then(|value| value.as_deref())?;
        if name == wanted {
            row.get(1).and_then(|value| value.as_deref())
        } else {
            None
        }
    })
}

fn normalise_sql(sql: &str) -> String {
    sql.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

fn parse_u32(text: Option<&str>) -> Result<u32, StorageFault> {
    text.and_then(|value| value.parse::<u32>().ok())
        .ok_or(StorageFault::Malformed)
}

fn parse_i64(text: Option<&str>) -> Result<i64, StorageFault> {
    text.and_then(|value| value.parse::<i64>().ok())
        .ok_or(StorageFault::Malformed)
}

fn first_text(row: &[Option<String>]) -> Option<&str> {
    row.first().and_then(|value| value.as_deref())
}

/// Charges one payer for `accounts` sponsored creations when within budget.
///
/// Returns `Ok(false)` without inserting or updating a charge when either the
/// per-payer or per-day payer bound is exhausted. The payer is bound as
/// lowercase hexadecimal text and stored through SQLite `unhex(?)`, preserving
/// the BLOB bytes of the native store.
///
/// # Errors
/// Returns a ledger [`Fault`] when storage or integer conversion fails.
pub fn charge<C: Connection>(
    conn: &mut C,
    clock: &dyn Clock,
    limits: SponsorLimits,
    network: &Network,
    payer: &solana_address::Address,
    accounts: usize,
) -> Result<bool, Fault> {
    let accounts = u32::try_from(accounts).map_err(|_| charge_fault())?;
    let payer_hex = hex::encode(payer.as_ref());
    let network_text = network.to_string();
    conn.transaction(Access::Write, |conn| {
        let day = i64::try_from(clock.now().as_secs() / 86_400)
            .map_err(|_| StorageFault::Malformed)?;
        conn.execute("DELETE FROM charges WHERE day < ?", &[Value::Integer(day)])?;
        let rows = conn.query(
            "SELECT CAST(accounts AS TEXT) FROM charges WHERE day = ? AND network = ? AND payer = unhex(?)",
            &[
                Value::Integer(day),
                Value::Text(&network_text),
                Value::Text(&payer_hex),
            ],
        )?;
        let used = rows
            .first()
            .map(|row| parse_u32(first_text(row)))
            .transpose()?;
        let total = used.unwrap_or(0).saturating_add(accounts);
        if total > limits.per_payer {
            return Ok(false);
        }
        if used.is_none() {
            let payer_rows = conn.query(
                "SELECT CAST(COUNT(*) AS TEXT) FROM charges WHERE day = ?",
                &[Value::Integer(day)],
            )?;
            let count = payer_rows
                .first()
                .map(|row| parse_i64(first_text(row)))
                .transpose()?
                .unwrap_or(0);
            let count = u32::try_from(count).unwrap_or(u32::MAX);
            if count >= limits.payers_per_day {
                return Ok(false);
            }
        }
        conn.execute(
            "INSERT INTO charges(day, network, payer, accounts) VALUES (?, ?, unhex(?), ?)
             ON CONFLICT(day, network, payer) DO UPDATE SET accounts = excluded.accounts",
            &[
                Value::Integer(day),
                Value::Text(&network_text),
                Value::Text(&payer_hex),
                Value::Integer(i64::from(total)),
            ],
        )?;
        Ok(true)
    })
    .map_err(|_| charge_fault())
}

#[cfg(test)]
mod tests {
    use r402_ledger_sql::{Access, Connection, StorageFault, Value};

    use super::{SponsorStoreError, initialise};

    struct FaultConnection {
        fault: StorageFault,
    }

    impl Connection for FaultConnection {
        fn execute(&mut self, _sql: &str, _params: &[Value<'_>]) -> Result<usize, StorageFault> {
            Err(self.fault)
        }

        fn query(
            &mut self,
            _sql: &str,
            _params: &[Value<'_>],
        ) -> Result<Vec<Vec<Option<String>>>, StorageFault> {
            Err(self.fault)
        }

        fn transaction<T>(
            &mut self,
            _access: Access,
            _body: impl FnOnce(&mut Self) -> Result<T, StorageFault>,
        ) -> Result<T, StorageFault> {
            Err(self.fault)
        }

        fn schema_version(&mut self) -> Result<i32, StorageFault> {
            Err(self.fault)
        }

        fn set_schema_version(&mut self, _version: i32) -> Result<(), StorageFault> {
            Err(self.fault)
        }
    }

    fn initialise_error(fault: StorageFault) -> SponsorStoreError {
        let mut connection = FaultConnection { fault };
        initialise(&mut connection).expect_err("initialise must fail")
    }

    #[test]
    fn initialise_maps_unusable_storage_to_open() {
        for fault in [
            StorageFault::Busy,
            StorageFault::ReadOnly,
            StorageFault::CannotOpen,
            StorageFault::Io,
            StorageFault::DiskFull,
        ] {
            assert!(
                matches!(initialise_error(fault), SponsorStoreError::Open),
                "{fault:?}"
            );
        }
    }

    #[test]
    fn initialise_maps_content_and_unknown_storage_faults_to_schema() {
        for fault in [
            StorageFault::Malformed,
            StorageFault::Corrupt,
            StorageFault::Other,
        ] {
            assert!(
                matches!(initialise_error(fault), SponsorStoreError::Schema),
                "{fault:?}"
            );
        }
    }
}
