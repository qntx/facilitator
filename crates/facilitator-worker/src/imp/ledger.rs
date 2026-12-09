use r402_ledger_sql::{Access, Connection, StorageFault, Value};
use wasm_bindgen::JsCast as _;
use wasm_bindgen::JsValue;
use wasm_bindgen::closure::ScopedClosure;
use worker::{js_sys, worker_sys};

const fn fault() -> StorageFault {
    StorageFault::Other
}

fn binding(value: &Value<'_>) -> JsValue {
    match value {
        Value::Null => JsValue::NULL,
        Value::Integer(value) => JsValue::from_str(&value.to_string()),
        Value::Text(value) => JsValue::from_str(value),
    }
}

fn bindings(params: &[Value<'_>]) -> js_sys::Array {
    let array = js_sys::Array::new();
    for value in params {
        array.push(&binding(value));
    }
    array
}

fn property(value: &JsValue, name: &str) -> Result<JsValue, StorageFault> {
    js_sys::Reflect::get(value, &JsValue::from_str(name)).map_err(|_| fault())
}

fn function(
    value: &JsValue,
    object: &JsValue,
    name: &str,
) -> Result<js_sys::Function, StorageFault> {
    property(object, name)?
        .dyn_into::<js_sys::Function>()
        .map_err(|_| {
            let _ = value;
            fault()
        })
}

fn row_value(value: &JsValue) -> Result<Option<String>, StorageFault> {
    if value.is_null() || value.is_undefined() {
        return Ok(None);
    }
    value.as_string().map(Some).ok_or(StorageFault::Malformed)
}

/// The Durable Object SQL connection driving `r402-ledger-sql`.
#[derive(Clone)]
pub struct DurableSql {
    storage: JsValue,
    sql: worker_sys::types::SqlStorage,
}

impl std::fmt::Debug for DurableSql {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DurableSql").finish_non_exhaustive()
    }
}

impl DurableSql {
    /// Creates a driver over one object's storage.
    #[must_use]
    pub fn new(storage: &worker::durable::Storage) -> Self {
        let raw = storage.as_raw();
        let sql = raw.sql();
        Self {
            storage: <worker_sys::types::DurableObjectStorage as AsRef<JsValue>>::as_ref(raw)
                .clone(),
            sql,
        }
    }

    fn query_rows(
        &self,
        sql: &str,
        params: &[Value<'_>],
    ) -> Result<Vec<Vec<Option<String>>>, StorageFault> {
        let cursor = self.sql.exec(sql, bindings(params)).map_err(|_| fault())?;
        let iterator = cursor.raw();
        let mut rows = Vec::new();
        loop {
            let next = iterator.next().map_err(|_| fault())?;
            if next.done() {
                break;
            }
            let array = js_sys::Array::from(&next.value());
            let capacity = usize::try_from(array.length()).unwrap_or(0);
            let mut row = Vec::with_capacity(capacity);
            for index in 0..array.length() {
                row.push(row_value(&array.get(index))?);
            }
            rows.push(row);
        }
        Ok(rows)
    }

    fn kv(&self) -> Result<JsValue, StorageFault> {
        property(self.storage.as_ref(), "kv")
    }

    fn kv_get(&self, key: &str) -> Result<JsValue, StorageFault> {
        let kv = self.kv()?;
        let get = function(&kv, &kv, "get")?;
        get.call1(&kv, &JsValue::from_str(key)).map_err(|_| fault())
    }

    fn kv_put(&self, key: &str, value: i32) -> Result<(), StorageFault> {
        let kv = self.kv()?;
        let put = function(&kv, &kv, "put")?;
        put.call2(
            &kv,
            &JsValue::from_str(key),
            &JsValue::from_f64(f64::from(value)),
        )
        .map_err(|_| fault())?;
        Ok(())
    }

    /// Deletes the ledger tables and schema marker, inside one transaction.
    ///
    /// # Errors
    ///
    /// Returns the storage fault when SQL or schema-marker storage fails.
    #[cfg(feature = "ledger-contract")]
    pub fn reset(&mut self) -> Result<(), StorageFault> {
        self.transaction(Access::Write, |conn| {
            conn.execute("DROP TABLE IF EXISTS settlements", &[])?;
            conn.execute("DROP TABLE IF EXISTS ledger", &[])?;
            conn.kv_delete("schema_version")
        })
    }

    #[cfg(feature = "ledger-contract")]
    fn kv_delete(&self, key: &str) -> Result<(), StorageFault> {
        let kv = self.kv()?;
        let delete = function(&kv, &kv, "delete")?;
        delete
            .call1(&kv, &JsValue::from_str(key))
            .map_err(|_| fault())?;
        Ok(())
    }
}

impl Connection for DurableSql {
    fn execute(&mut self, sql: &str, params: &[Value<'_>]) -> Result<usize, StorageFault> {
        self.sql.exec(sql, bindings(params)).map_err(|_| fault())?;
        let rows = self.query_rows("SELECT CAST(changes() AS TEXT)", &[])?;
        rows.first()
            .and_then(|row| row.first())
            .and_then(Option::as_deref)
            .and_then(|value| value.parse::<usize>().ok())
            .ok_or(StorageFault::Malformed)
    }

    fn query(
        &mut self,
        sql: &str,
        params: &[Value<'_>],
    ) -> Result<Vec<Vec<Option<String>>>, StorageFault> {
        let rows = self.query_rows(sql, params)?;
        if !sql.contains("FROM sqlite_schema") {
            return Ok(rows);
        }
        // wrangler's local host keeps object names in its own user-visible
        // table; it is host metadata, not part of the ledger schema.
        Ok(rows
            .into_iter()
            .filter(|row| {
                !row.get(1)
                    .and_then(Option::as_deref)
                    .is_some_and(|name| name.starts_with("__miniflare_do_"))
            })
            .collect())
    }

    fn transaction<T>(
        &mut self,
        _access: Access,
        body: impl FnOnce(&mut Self) -> Result<T, StorageFault>,
    ) -> Result<T, StorageFault> {
        let mut connection = self.clone();
        let mut body = Some(body);
        let mut outcome = None;
        let mut callback = || -> Result<JsValue, JsValue> {
            let Some(body) = body.take() else {
                return Err(JsValue::from_str("ledger transaction callback reused"));
            };
            match body(&mut connection) {
                Ok(value) => {
                    outcome = Some(Ok(value));
                    Ok(JsValue::UNDEFINED)
                }
                Err(error) => {
                    outcome = Some(Err(error));
                    Err(JsValue::from_str("ledger transaction rollback"))
                }
            }
        };
        let closure =
            ScopedClosure::<dyn FnMut() -> Result<JsValue, JsValue>>::borrow_mut(&mut callback);
        let storage = self.storage.as_ref();
        let method = property(storage, "transactionSync")?
            .dyn_into::<js_sys::Function>()
            .map_err(|_| fault())?;
        let call = method.call1(storage, closure.as_js_value());
        drop(closure);
        outcome.unwrap_or_else(|| {
            if call.is_err() {
                Err(fault())
            } else {
                Err(StorageFault::Malformed)
            }
        })
    }

    fn schema_version(&mut self) -> Result<i32, StorageFault> {
        let value = self.kv_get("schema_version")?;
        if value.is_null() || value.is_undefined() {
            return Ok(0);
        }
        value
            .as_f64()
            .and_then(|number| number.to_string().parse::<i32>().ok())
            .ok_or(StorageFault::Malformed)
    }

    fn set_schema_version(&mut self, version: i32) -> Result<(), StorageFault> {
        self.kv_put("schema_version", version)
    }
}

/// A `Send` wrapper for the single-threaded Durable Object SQL handle.
pub struct SendDurableSql(pub worker::send::SendWrapper<DurableSql>);

impl std::fmt::Debug for SendDurableSql {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SendDurableSql").finish_non_exhaustive()
    }
}

impl Connection for SendDurableSql {
    fn execute(&mut self, sql: &str, params: &[Value<'_>]) -> Result<usize, StorageFault> {
        self.0.execute(sql, params)
    }

    fn query(
        &mut self,
        sql: &str,
        params: &[Value<'_>],
    ) -> Result<Vec<Vec<Option<String>>>, StorageFault> {
        self.0.query(sql, params)
    }

    fn transaction<T>(
        &mut self,
        access: Access,
        body: impl FnOnce(&mut Self) -> Result<T, StorageFault>,
    ) -> Result<T, StorageFault> {
        self.0.transaction(access, |inner| {
            let mut wrapper = Self(worker::send::SendWrapper::new(inner.clone()));
            body(&mut wrapper)
        })
    }

    fn schema_version(&mut self) -> Result<i32, StorageFault> {
        self.0.schema_version()
    }

    fn set_schema_version(&mut self, version: i32) -> Result<(), StorageFault> {
        self.0.set_schema_version(version)
    }
}
