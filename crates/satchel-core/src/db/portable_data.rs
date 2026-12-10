//! The tables of the portable platform export, and the only SQL that reads and
//! writes them.
//!
//! Table names are the constants below and column names come from the schema,
//! so no identifier in a statement is ever taken from an export file.
//!
//! An export carries no secret: redacted columns are never selected.
//! `accounts.config` stays out of both generic statement builders. An import
//! writes it only as a [`SealedConfig`], from an `enc:v2` ciphertext this
//! profile's key opens for that account. All of that crypto happens before the
//! write lock: loading the key can wait for the profile key lock, which a
//! credential reset holds while it waits for the writer.

use std::collections::{BTreeMap, HashMap};
use std::future::Future;

use sqlx::{Executor, Row, Sqlite, SqliteConnection, SqlitePool, Transaction};

use super::webhooks::WebhookRepository;
use crate::accounts::SealedConfig;
use crate::utils::crypto::{self, SecretContext};

/// One exported row: column name to its value as text.
pub type PortableRow = BTreeMap<String, Option<String>>;

/// Stands in for a redacted value on the way out and is recognised again on the
/// way in. A plain marker rather than an empty string: the import has to tell
/// "the exporter withheld this" from "the value really is empty".
const REDACTED_MARKER: &str = "redacted";

/// The credential column of `accounts`.
const SEALED_COLUMN: &str = "config";

/// Message key for an import file whose stored sign-in is not usable here.
const CONFIG_REJECTED: &str = "backend.errors.importAccountConfigRejected";

pub struct PortableTable {
    pub name: &'static str,
    /// Conflict target of the import upsert. Must match the table's primary key.
    primary_key: &'static [&'static str],
    redacted_columns: &'static [&'static str],
}

/// A table without a conflict target would have to fall back to a replacing
/// insert, which is exactly what the import must never do.
const _: () = {
    let mut index = 0;
    while index < PORTABLE_TABLES.len() {
        assert!(
            !PORTABLE_TABLES[index].primary_key.is_empty(),
            "every portable table needs a primary key"
        );
        index += 1;
    }
};

/// The columns are not listed here: they are read from the schema at run time
/// (see [`columns`]). A hand-kept list drifts away with every migration that
/// adds a column, and the loss is silent — the export simply stops carrying it.
pub const PORTABLE_TABLES: &[PortableTable] = &[
    PortableTable {
        name: "accounts",
        primary_key: &["id"],
        // `config` holds the account secrets: IMAP/SMTP passwords and OAuth
        // refresh tokens.
        redacted_columns: &[SEALED_COLUMN, "credentials_ref"],
    },
    PortableTable {
        name: "folders",
        primary_key: &["id"],
        redacted_columns: &[],
    },
    PortableTable {
        name: "account_aliases",
        primary_key: &["id"],
        redacted_columns: &[],
    },
    PortableTable {
        name: "signatures",
        primary_key: &["id"],
        redacted_columns: &[],
    },
    PortableTable {
        name: "templates",
        primary_key: &["id"],
        redacted_columns: &[],
    },
    PortableTable {
        name: "rules",
        primary_key: &["id"],
        redacted_columns: &[],
    },
    PortableTable {
        name: "blocked_senders",
        primary_key: &["id"],
        redacted_columns: &[],
    },
    PortableTable {
        name: "smart_folders",
        primary_key: &["id"],
        redacted_columns: &[],
    },
    PortableTable {
        name: "vacation_settings",
        primary_key: &["account_id"],
        redacted_columns: &[],
    },
    PortableTable {
        name: "calendar_events",
        primary_key: &["id"],
        redacted_columns: &[],
    },
    // Local task lists exist nowhere else, and a task created for a remote
    // list may not have reached its server. Everything else of a remote list
    // comes back through sync; see `row_filter`. Lists before tasks, for the
    // foreign key.
    PortableTable {
        name: "task_lists",
        primary_key: &["id"],
        redacted_columns: &[],
    },
    PortableTable {
        name: "tasks",
        primary_key: &["id"],
        redacted_columns: &[],
    },
    PortableTable {
        name: "provider_labels",
        primary_key: &["id"],
        redacted_columns: &[],
    },
    PortableTable {
        name: "contacts",
        primary_key: &["id"],
        redacted_columns: &[],
    },
    PortableTable {
        name: "plugin_state",
        primary_key: &["plugin_id", "key"],
        redacted_columns: &[],
    },
    PortableTable {
        name: "plugin_permissions",
        primary_key: &["plugin_id", "capability"],
        redacted_columns: &[],
    },
    PortableTable {
        name: "local_webhooks",
        primary_key: &["id"],
        redacted_columns: &["secret"],
    },
];

/// Which rows of a table travel. Remote tasks stay behind: their ids differ
/// between devices (a task created here keeps its own id, the same task pulled
/// elsewhere gets one derived from its href), so importing them would collide
/// with `idx_tasks_remote` on a device that already synced the account.
fn row_filter(table: &str) -> &'static str {
    match table {
        "task_lists" => {
            " WHERE provider = 'local' OR id IN (SELECT list_id FROM tasks WHERE pending_op = 'create')"
        }
        "tasks" => {
            " WHERE list_id IN (SELECT id FROM task_lists WHERE provider = 'local')
               OR (pending_op = 'create' AND remote_id IS NULL)"
        }
        _ => "",
    }
}

/// A portable table together with the columns generic statements may name.
/// Only [`columns`] builds one.
pub struct PortableColumns {
    table: &'static PortableTable,
    names: Vec<String>,
}

/// Column names of one portable table, in schema order, without
/// `accounts.config`.
///
/// `pragma_table_info` leaves out generated and hidden columns, which is what
/// the insert wants anyway.
async fn columns<'e, E>(
    executor: E,
    table: &'static PortableTable,
) -> Result<PortableColumns, String>
where
    E: Executor<'e, Database = Sqlite>,
{
    let mut names: Vec<String> = sqlx::query_scalar("SELECT name FROM pragma_table_info(?)")
        .bind(table.name)
        .fetch_all(executor)
        .await
        .map_err(|err| format!("columns of {}: {err}", table.name))?;
    if names.is_empty() {
        return Err(format!(
            "portable table {} is not in the schema",
            table.name
        ));
    }
    if table.name == "accounts" {
        names.retain(|name| !name.eq_ignore_ascii_case(SEALED_COLUMN));
    }
    Ok(PortableColumns { table, names })
}

/// The export statement and the columns it reads: everything but the redacted
/// ones, which are never loaded.
fn export_statement(columns: &PortableColumns) -> (String, Vec<&str>) {
    let table = columns.table;
    let read = columns
        .names
        .iter()
        .map(String::as_str)
        .filter(|column| !table.redacted_columns.contains(column))
        .collect::<Vec<_>>();
    let selections = read
        .iter()
        .map(|column| format!("CAST(\"{column}\" AS TEXT) AS \"{column}\""))
        .collect::<Vec<_>>()
        .join(", ");
    let sql = format!(
        "SELECT {selections} FROM {}{}",
        table.name,
        row_filter(table.name)
    );
    (sql, read)
}

/// Reads one table. Redacted columns carry the marker.
pub async fn export_table(
    pool: &SqlitePool,
    table: &'static PortableTable,
) -> Result<Vec<PortableRow>, String> {
    let columns = columns(pool, table).await?;
    let (sql, read) = export_statement(&columns);
    let rows = sqlx::query(&sql)
        .fetch_all(pool)
        .await
        .map_err(|err| err.to_string())?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let mut item = PortableRow::new();
        for column in &read {
            let value = row
                .try_get::<Option<String>, _>(*column)
                .map_err(|err| err.to_string())?;
            item.insert(column.to_string(), value);
        }
        for column in table.redacted_columns {
            item.insert(column.to_string(), Some(REDACTED_MARKER.to_string()));
        }
        out.push(item);
    }
    Ok(out)
}

/// One generated write and its bind values, in order.
struct Statement<'a> {
    sql: String,
    values: Vec<Option<&'a str>>,
}

fn value<'r>(row: &'r PortableRow, column: &str) -> Option<&'r str> {
    row.get(column).and_then(|value| value.as_deref())
}

/// Only what the file and the current schema agree on. Columns an older export
/// does not carry stay out of the statement, so the local value is left alone;
/// columns a newer export carries and this schema does not are ignored.
fn present_columns<'a>(
    columns: &'a PortableColumns,
    row: &PortableRow,
) -> Result<Vec<&'a str>, String> {
    let table = columns.table;
    let present = columns
        .names
        .iter()
        .map(String::as_str)
        .filter(|column| row.contains_key(*column))
        .collect::<Vec<_>>();
    for key in table.primary_key {
        if !present.contains(key) {
            return Err(format!("import {}: row without {key}", table.name));
        }
    }
    Ok(present)
}

/// A redacted export carries a marker where the secret was. Writing it back
/// would replace a working credential with the word "redacted", so those
/// columns are left out of the update and keep whatever is here already.
fn is_withheld(table: &PortableTable, row: &PortableRow, column: &str) -> bool {
    table.redacted_columns.contains(&column) && value(row, column) == Some(REDACTED_MARKER)
}

/// A row that does not exist locally has nothing to keep. It gets an empty
/// value rather than the marker, so no password-shaped string is stored.
fn inserted_value<'r>(
    table: &PortableTable,
    row: &'r PortableRow,
    column: &str,
) -> Option<&'r str> {
    if is_withheld(table, row, column) {
        Some("")
    } else {
        value(row, column)
    }
}

/// The upsert for every table without a sealed column.
fn upsert_statement<'a>(
    columns: &PortableColumns,
    row: &'a PortableRow,
) -> Result<Statement<'a>, String> {
    let table = columns.table;
    let present = present_columns(columns, row)?;
    let placeholders = std::iter::repeat_n("?", present.len())
        .collect::<Vec<_>>()
        .join(", ");
    let column_list = present.join(", ");
    let conflict_target = table.primary_key.join(", ");
    let assignments = present
        .iter()
        .filter(|column| !table.primary_key.contains(*column))
        .filter(|column| !is_withheld(table, row, column))
        .map(|column| format!("{column} = excluded.{column}"))
        .collect::<Vec<_>>()
        .join(", ");
    // Never `INSERT OR REPLACE`: with foreign_keys=ON that deletes the
    // conflicting row and fires every ON DELETE CASCADE hanging off it, wiping
    // child tables the import does not carry. The upsert keeps the row alive.
    let conflict_action = if assignments.is_empty() {
        "DO NOTHING".to_string()
    } else {
        format!("DO UPDATE SET {assignments}")
    };
    Ok(Statement {
        sql: format!(
            "INSERT INTO {} ({column_list}) VALUES ({placeholders}) ON CONFLICT({conflict_target}) {conflict_action}",
            table.name
        ),
        values: present
            .iter()
            .map(|column| inserted_value(table, row, column))
            .collect(),
    })
}

/// The update of an existing account's other columns. An upsert cannot do
/// this: its insert half would have to name `config`, which is `NOT NULL`.
fn update_statement<'a>(
    columns: &PortableColumns,
    row: &'a PortableRow,
) -> Result<Option<Statement<'a>>, String> {
    let table = columns.table;
    let assigned = present_columns(columns, row)?
        .into_iter()
        .filter(|column| !table.primary_key.contains(column))
        .filter(|column| !is_withheld(table, row, column))
        .collect::<Vec<_>>();
    if assigned.is_empty() {
        return Ok(None);
    }
    let assignments = assigned
        .iter()
        .map(|column| format!("{column} = ?"))
        .collect::<Vec<_>>()
        .join(", ");
    let keys = table
        .primary_key
        .iter()
        .map(|key| format!("{key} = ?"))
        .collect::<Vec<_>>()
        .join(" AND ");
    Ok(Some(Statement {
        sql: format!("UPDATE {} SET {assignments} WHERE {keys}", table.name),
        values: assigned
            .iter()
            .chain(table.primary_key)
            .map(|column| value(row, column))
            .collect(),
    }))
}

async fn execute(
    conn: &mut SqliteConnection,
    table: &PortableTable,
    statement: Statement<'_>,
) -> Result<u64, String> {
    let mut query = sqlx::query(&statement.sql);
    for value in statement.values {
        query = query.bind(value);
    }
    let result = query
        .execute(conn)
        .await
        .map_err(|err| format!("import {}: {err}", table.name))?;
    Ok(result.rows_affected())
}

fn config_rejected(account: &str) -> String {
    serde_json::json!({ "key": CONFIG_REJECTED, "params": { "account": account } }).to_string()
}

/// The ciphertext a row asks to store; `None` keeps what is here.
fn supplied_config(row: &PortableRow) -> Option<&str> {
    value(row, SEALED_COLUMN).filter(|stored| *stored != REDACTED_MARKER)
}

/// Opens a config from an import file for `account_id` and seals it again.
/// `enc:v1` is not bound to an account, so only `enc:v2` is accepted.
fn reseal(
    key: &[u8; 32],
    account_id: &str,
    row: &PortableRow,
    stored: &str,
) -> Result<SealedConfig, String> {
    let rejected = || config_rejected(value(row, "email").unwrap_or(account_id));
    if crypto::is_legacy_encrypted(stored) {
        return Err(rejected());
    }
    let config = crypto::decrypt_with_key(stored, key, SecretContext::account_config(account_id))
        .map_err(|_| rejected())?;
    SealedConfig::seal_with(account_id, &config, key)
}

/// What the import may put into `accounts.config`, sealed before it begins.
#[derive(Default)]
struct PreparedConfigs {
    /// By account id and the value the file carries.
    supplied: HashMap<(String, String), SealedConfig>,
    /// For an account that arrives without a login. A missing key only fails
    /// the import where such an account turns out to be new.
    empty: HashMap<String, Result<SealedConfig, String>>,
}

impl PreparedConfigs {
    /// Checks every config the file supplies, also in rows skipped later.
    fn new(accounts: &[PortableRow], key: Result<[u8; 32], String>) -> Result<Self, String> {
        let mut configs = Self::default();
        for row in accounts {
            let id = value(row, "id");
            if let Some(stored) = supplied_config(row) {
                let id = id.ok_or("import accounts: row without id")?;
                let key = key.as_ref().map_err(Clone::clone)?;
                let sealed = reseal(key, id, row, stored)?;
                configs.supplied.insert((id.into(), stored.into()), sealed);
            } else if let Some(id) = id {
                let sealed = key
                    .as_ref()
                    .map_err(Clone::clone)
                    .and_then(|key| SealedConfig::seal_with(id, "{}", key));
                configs.empty.insert(id.into(), sealed);
            }
        }
        Ok(configs)
    }
}

async fn insert_account(
    conn: &mut SqliteConnection,
    id: &str,
    row: &PortableRow,
    table: &PortableTable,
    config: &SealedConfig,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO accounts
         (id, display_name, email, provider, config, credentials_ref, created_at, updated_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(id)
    .bind(value(row, "display_name"))
    .bind(value(row, "email"))
    .bind(value(row, "provider"))
    .bind(config.as_str())
    .bind(inserted_value(table, row, "credentials_ref"))
    .bind(value(row, "created_at"))
    .bind(value(row, "updated_at"))
    .execute(conn)
    .await?;
    Ok(())
}

async fn set_account_config(
    conn: &mut SqliteConnection,
    id: &str,
    config: &SealedConfig,
) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE accounts SET config = ? WHERE id = ?")
        .bind(config.as_str())
        .bind(id)
        .execute(conn)
        .await?;
    Ok(())
}

async fn write_account(
    conn: &mut SqliteConnection,
    columns: &PortableColumns,
    row: &PortableRow,
    configs: &PreparedConfigs,
) -> Result<u64, String> {
    let table = columns.table;
    let update = update_statement(columns, row)?;
    let id = value(row, "id").ok_or("import accounts: row without id")?;
    let unprepared = || format!("import accounts: {id} was not part of the checked rows");
    // A missing or redacted config keeps the one that is here.
    let supplied = match supplied_config(row) {
        Some(stored) => {
            let key = (id.to_string(), stored.to_string());
            Some(configs.supplied.get(&key).ok_or_else(unprepared)?)
        }
        None => None,
    };
    let failed = |err: sqlx::Error| format!("import {}: {err}", table.name);
    let exists: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM accounts WHERE id = ?)")
        .bind(id)
        .fetch_one(&mut *conn)
        .await
        .map_err(failed)?;
    let mut written = 0;
    if !exists {
        let config = match supplied {
            Some(config) => config,
            None => configs
                .empty
                .get(id)
                .ok_or_else(unprepared)?
                .as_ref()
                .map_err(Clone::clone)?,
        };
        insert_account(conn, id, row, table, config)
            .await
            .map_err(failed)?;
        written = 1;
    } else if let Some(config) = supplied {
        set_account_config(conn, id, config).await.map_err(failed)?;
        written = 1;
    }
    if let Some(statement) = update {
        written = written.max(execute(conn, table, statement).await?);
    }
    // Allowing a local address is a choice made on this device, for the address
    // it was made for: an import neither brings nor keeps it.
    sqlx::query("UPDATE accounts SET feed_local_origin = NULL WHERE id = ?")
        .bind(id)
        .execute(conn)
        .await
        .map_err(failed)?;
    Ok(written)
}

/// One platform import: a single transaction that holds the write lock from the
/// start, so nothing the caller checked can change before it is written.
/// Dropping it rolls everything back.
pub struct PortableImport {
    tx: Transaction<'static, Sqlite>,
    configs: PreparedConfigs,
}

impl PortableImport {
    /// `accounts` are the account rows of the file. Every config they supply is
    /// checked here, and only these rows can be written later.
    pub async fn begin(pool: &SqlitePool, accounts: &[PortableRow]) -> Result<Self, String> {
        Self::begin_with_key(pool, accounts, crypto::master_key()).await
    }

    async fn begin_with_key(
        pool: &SqlitePool,
        accounts: &[PortableRow],
        key: impl Future<Output = Result<[u8; 32], String>>,
    ) -> Result<Self, String> {
        let configs = PreparedConfigs::new(accounts, key.await)?;
        let tx = pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|err| err.to_string())?;
        Ok(Self { tx, configs })
    }

    /// For the caller's checks, which have to see what the import writes to.
    pub fn connection(&mut self) -> &mut SqliteConnection {
        &mut self.tx
    }

    pub async fn columns(
        &mut self,
        table: &'static PortableTable,
    ) -> Result<PortableColumns, String> {
        columns(&mut *self.tx, table).await
    }

    /// Write one checked row and report the rows affected.
    pub async fn write_row(
        &mut self,
        columns: &PortableColumns,
        row: &PortableRow,
    ) -> Result<u64, String> {
        let table = columns.table;
        // An import over an existing webhook is an edit: queued sends built
        // for the old target, secret or content must not survive it.
        let webhook_id = (table.name == "local_webhooks")
            .then(|| value(row, "id"))
            .flatten();
        let before = match webhook_id {
            Some(id) => WebhookRepository::delivery_shape(&mut self.tx, id)
                .await
                .map_err(|err| err.to_string())?,
            None => None,
        };
        let written = if table.name == "accounts" {
            write_account(&mut self.tx, columns, row, &self.configs).await?
        } else {
            execute(&mut self.tx, table, upsert_statement(columns, row)?).await?
        };
        if let Some(id) = webhook_id {
            WebhookRepository::drop_pending_if_changed(&mut self.tx, id, before)
                .await
                .map_err(|err| err.to_string())?;
        }
        Ok(written)
    }

    pub async fn commit(self) -> Result<(), String> {
        self.tx.commit().await.map_err(|err| err.to_string())
    }

    pub async fn rollback(self) -> Result<(), String> {
        self.tx.rollback().await.map_err(|err| err.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::accounts::decrypt_account_config;
    use crate::utils::crypto::{encrypt_aead_with_key, seed_master_key_for_tests};
    use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};

    const LOGIN: &str = r#"{"imap":{"password":"hunter2"}}"#;

    async fn migrated_pool() -> SqlitePool {
        seed_master_key_for_tests();
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::migrate!("./src/db/migrations")
            .run(&pool)
            .await
            .unwrap();
        pool
    }

    fn table(name: &str) -> &'static PortableTable {
        PORTABLE_TABLES
            .iter()
            .find(|table| table.name == name)
            .unwrap()
    }

    fn row(values: &[(&str, &str)]) -> PortableRow {
        values
            .iter()
            .map(|(key, value)| (key.to_string(), Some(value.to_string())))
            .collect()
    }

    fn account_row(id: &str, extra: &[(&str, &str)]) -> PortableRow {
        let mut item = row(&[
            ("id", id),
            ("display_name", "Imported"),
            ("email", "me@example.test"),
            ("provider", "imap"),
            ("credentials_ref", REDACTED_MARKER),
            ("created_at", ""),
            ("updated_at", ""),
        ]);
        item.extend(row(extra));
        item
    }

    async fn import_accounts(pool: &SqlitePool, rows: &[PortableRow]) -> Result<(), String> {
        let mut import = PortableImport::begin(pool, rows).await?;
        let columns = import.columns(table("accounts")).await?;
        for item in rows {
            import.write_row(&columns, item).await?;
        }
        import.commit().await
    }

    /// An existing account with a working login.
    async fn seed_login(pool: &SqlitePool) -> String {
        let sealed = SealedConfig::seal("account", LOGIN).unwrap();
        sqlx::query(
            "INSERT INTO accounts
             (id, display_name, email, provider, config, credentials_ref, created_at, updated_at)
             VALUES ('account', 'Local', 'me@example.test', 'imap', ?, 'ref', '', '')",
        )
        .bind(sealed.as_str())
        .execute(pool)
        .await
        .unwrap();
        sealed.as_str().to_string()
    }

    async fn stored(pool: &SqlitePool, id: &str) -> (String, String, String) {
        sqlx::query_as("SELECT config, credentials_ref, display_name FROM accounts WHERE id = ?")
            .bind(id)
            .fetch_one(pool)
            .await
            .unwrap()
    }

    fn opened(id: &str, config: &str) -> String {
        decrypt_account_config(id, config).unwrap().into_string()
    }

    /// `config` must not reach either generic builder, whatever a row carries.
    #[tokio::test]
    async fn no_generated_statement_names_the_account_config() {
        let pool = migrated_pool().await;
        let names_config = |sql: &str| {
            sql.split(|c: char| !c.is_alphanumeric() && c != '_')
                .any(|word| word.eq_ignore_ascii_case("config"))
        };
        for table in PORTABLE_TABLES {
            let columns = columns(&pool, table).await.unwrap();
            let (export, read) = export_statement(&columns);
            for column in table.redacted_columns {
                assert!(!read.contains(column), "{} reads {column}", table.name);
            }
            if table.name != "accounts" {
                continue;
            }
            let mut everything: PortableRow = columns
                .names
                .iter()
                .map(|name| (name.clone(), Some("value".to_string())))
                .collect();
            everything.insert("config".into(), Some("value".into()));
            assert!(!columns.names.iter().any(|name| name == "config"));
            assert!(!names_config(&export), "{export}");
            let update = update_statement(&columns, &everything).unwrap().unwrap();
            assert!(!names_config(&update.sql), "{}", update.sql);
            let upsert = upsert_statement(&columns, &everything).unwrap();
            assert!(!names_config(&upsert.sql), "{}", upsert.sql);
        }
    }

    #[tokio::test]
    async fn a_new_account_gets_an_empty_config_sealed_for_it() {
        let pool = migrated_pool().await;
        let redacted = account_row("redacted-config", &[("config", REDACTED_MARKER)]);
        let missing = account_row("no-config", &[("kind", "rss")]);
        import_accounts(&pool, &[redacted, missing]).await.unwrap();
        for id in ["redacted-config", "no-config"] {
            let (config, credentials_ref, name) = stored(&pool, id).await;
            assert!(config.starts_with("enc:v2:"), "{config}");
            assert_eq!(opened(id, &config), "{}");
            assert_eq!(credentials_ref, "");
            assert_eq!(name, "Imported");
        }
        let kind: String = sqlx::query_scalar("SELECT kind FROM accounts WHERE id = 'no-config'")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(kind, "rss");
    }

    #[tokio::test]
    async fn an_existing_account_keeps_its_login_unless_a_usable_one_arrives() {
        let pool = migrated_pool().await;
        let before = seed_login(&pool).await;
        let redacted = account_row("account", &[("config", REDACTED_MARKER)]);
        let mut null = account_row("account", &[]);
        null.insert("config".into(), None);
        for item in [redacted, null, account_row("account", &[])] {
            import_accounts(&pool, &[item]).await.unwrap();
            let (config, credentials_ref, name) = stored(&pool, "account").await;
            assert_eq!(config, before);
            assert_eq!(credentials_ref, "ref");
            assert_eq!(name, "Imported");
        }

        let other = r#"{"imap":{"password":"changed"}}"#;
        let supplied = SealedConfig::seal("account", other).unwrap();
        let item = account_row("account", &[("config", supplied.as_str())]);
        import_accounts(&pool, &[item]).await.unwrap();
        let (config, _, _) = stored(&pool, "account").await;
        assert_ne!(config, supplied.as_str(), "sealed again on the way in");
        assert_eq!(opened("account", &config), other);
    }

    #[tokio::test]
    async fn a_config_this_profile_cannot_open_rolls_the_import_back() {
        let pool = migrated_pool().await;
        let before = seed_login(&pool).await;
        let foreign =
            encrypt_aead_with_key(LOGIN, &[9; 32], SecretContext::account_config("account"))
                .unwrap();
        let elsewhere = SealedConfig::seal("another-account", LOGIN).unwrap();
        for refused in [
            foreign.as_str(),
            elsewhere.as_str(),
            LOGIN,
            "",
            "enc:v2:x:y",
        ] {
            let rows = [
                account_row("fresh", &[]),
                account_row("account", &[]),
                account_row("account", &[("config", refused)]),
            ];
            let error = import_accounts(&pool, &rows).await.unwrap_err();
            assert!(error.contains(CONFIG_REJECTED), "{refused}: {error}");
            assert!(error.contains("me@example.test"), "{error}");
            let (config, _, name) = stored(&pool, "account").await;
            assert_eq!((config.as_str(), name.as_str()), (before.as_str(), "Local"));
            assert_eq!(opened("account", &config), LOGIN);
            let accounts: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM accounts")
                .fetch_one(&pool)
                .await
                .unwrap();
            assert_eq!(accounts, 1, "{refused}");
        }
    }

    /// `enc:v1` as written before ciphertexts were bound to their row.
    fn seal_v1(plain: &str) -> String {
        use aes_gcm::{aead::Aead, Aes256Gcm, KeyInit, Nonce};
        use base64::{engine::general_purpose::STANDARD, Engine};
        let nonce = *b"satchel-nonc";
        let ciphertext = Aes256Gcm::new_from_slice(&[7; 32])
            .unwrap()
            .encrypt(&Nonce::from(nonce), plain.as_bytes())
            .unwrap();
        format!(
            "enc:v1:{}:{}",
            STANDARD.encode(nonce),
            STANDARD.encode(ciphertext)
        )
    }

    /// Nothing says which account an `enc:v1` value was written for.
    #[tokio::test]
    async fn a_legacy_config_is_refused_for_any_account() {
        let pool = migrated_pool().await;
        let before = seed_login(&pool).await;
        let legacy = seal_v1(LOGIN);
        // It does open with this profile's key, under whichever id is asked.
        for id in ["account", "another-account"] {
            assert_eq!(opened(id, &legacy), LOGIN);
        }
        for id in ["account", "another-account"] {
            let rows = [
                account_row("fresh", &[]),
                account_row(id, &[("config", legacy.as_str())]),
            ];
            let error = import_accounts(&pool, &rows).await.unwrap_err();
            assert!(error.contains(CONFIG_REJECTED), "{id}: {error}");
            let accounts: Vec<(String, String, String)> =
                sqlx::query_as("SELECT id, config, display_name FROM accounts")
                    .fetch_all(&pool)
                    .await
                    .unwrap();
            assert_eq!(
                accounts,
                [("account".into(), before.clone(), "Local".into())],
                "{id}"
            );
        }
    }

    /// The key may need the profile lock, whose holder may want the writer.
    /// What it returns is the only key the import uses.
    #[tokio::test]
    async fn the_key_is_resolved_before_the_write_lock_and_used_for_all_of_it() {
        let profile = tempfile::tempdir().unwrap();
        let options = SqliteConnectOptions::new()
            .filename(profile.path().join("satchel.db"))
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .busy_timeout(std::time::Duration::from_millis(100));
        let connect = || {
            SqlitePoolOptions::new()
                .max_connections(1)
                .connect_with(options.clone())
        };
        seed_master_key_for_tests();
        let pool = connect().await.unwrap();
        sqlx::migrate!("./src/db/migrations")
            .run(&pool)
            .await
            .unwrap();
        let reset = connect().await.unwrap();
        const KEY: [u8; 32] = [9; 32];
        let resolve = async {
            let writer = reset.begin_with("BEGIN IMMEDIATE").await;
            writer
                .map_err(|err| format!("the import already writes: {err}"))?
                .rollback()
                .await
                .map_err(|err| err.to_string())?;
            Ok(KEY)
        };
        let supplied =
            SealedConfig::seal_with("supplied", LOGIN, &KEY).expect("seal under the other key");
        let rows = [
            account_row("supplied", &[("config", supplied.as_str())]),
            account_row("empty", &[]),
        ];

        let mut import = PortableImport::begin_with_key(&pool, &rows, resolve)
            .await
            .unwrap();
        let columns = import.columns(table("accounts")).await.unwrap();
        for item in &rows {
            import.write_row(&columns, item).await.unwrap();
        }
        import.commit().await.unwrap();

        for (id, expected) in [("supplied", LOGIN), ("empty", "{}")] {
            let (config, _, _) = stored(&pool, id).await;
            let plain =
                crypto::decrypt_with_key(&config, &KEY, SecretContext::account_config(id)).unwrap();
            assert_eq!(plain, expected, "{id}");
        }
    }

    /// Checks made through the import stay true until it commits.
    #[tokio::test]
    async fn no_other_writer_commits_between_the_first_read_and_the_import() {
        let profile = tempfile::tempdir().unwrap();
        let options = SqliteConnectOptions::new()
            .filename(profile.path().join("satchel.db"))
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .busy_timeout(std::time::Duration::from_millis(100));
        let connect = || {
            SqlitePoolOptions::new()
                .max_connections(1)
                .connect_with(options.clone())
        };
        let pool = connect().await.unwrap();
        sqlx::migrate!("./src/db/migrations")
            .run(&pool)
            .await
            .unwrap();
        let competitor = connect().await.unwrap();
        let competing_write = || {
            sqlx::query(
                "INSERT INTO local_webhooks (id, url, created_at, updated_at)
                 VALUES ('other', 'http://127.0.0.1/other', '', '')",
            )
            .execute(&competitor)
        };

        let mut import = PortableImport::begin(&pool, &[]).await.unwrap();
        let columns = import.columns(table("local_webhooks")).await.unwrap();
        let seen: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM local_webhooks")
            .fetch_one(import.connection())
            .await
            .unwrap();
        assert_eq!(seen, 0);
        assert!(
            competing_write().await.is_err(),
            "another connection committed ahead of the import"
        );
        let incoming = row(&[
            ("id", "hook"),
            ("url", "http://127.0.0.1/a"),
            ("created_at", ""),
            ("updated_at", ""),
        ]);
        import.write_row(&columns, &incoming).await.unwrap();
        import.commit().await.unwrap();
        competing_write().await.unwrap();
    }

    /// The upsert only protects the child rows while the conflict target is the
    /// real primary key of the table.
    #[tokio::test]
    async fn portable_primary_keys_match_the_schema() {
        let pool = migrated_pool().await;
        for table in PORTABLE_TABLES {
            let actual: Vec<String> = sqlx::query_scalar(
                "SELECT name FROM pragma_table_info(?) WHERE pk > 0 ORDER BY pk",
            )
            .bind(table.name)
            .fetch_all(&pool)
            .await
            .unwrap_or_else(|err| panic!("primary key of {}: {err}", table.name));
            assert_eq!(actual, table.primary_key, "primary key of {}", table.name);
        }
    }

    /// The export must carry every column the schema has. Reading the list from
    /// `pragma_table_info` is what makes that true — this test goes red the
    /// moment a hand-kept list comes back or a portable table is renamed away.
    #[tokio::test]
    async fn portable_tables_cover_every_schema_column() {
        let pool = migrated_pool().await;
        for table in PORTABLE_TABLES {
            let schema: Vec<String> = sqlx::query_scalar("SELECT name FROM pragma_table_info(?)")
                .bind(table.name)
                .fetch_all(&pool)
                .await
                .unwrap_or_else(|err| panic!("columns of {}: {err}", table.name));
            assert!(!schema.is_empty(), "{} is not in the schema", table.name);

            let named = columns(&pool, table)
                .await
                .unwrap_or_else(|err| panic!("{err}"))
                .names;
            let mut expected = schema.clone();
            if table.name == "accounts" {
                // Never in a generic statement; the export marks it redacted.
                expected.retain(|name| name != "config");
            }
            assert_eq!(named, expected, "named columns of {}", table.name);

            for column in table.redacted_columns {
                assert!(
                    schema.iter().any(|name| name == column),
                    "{}.{column} is not in the schema",
                    table.name
                );
            }
        }
    }

    #[tokio::test]
    async fn a_redacted_value_keeps_the_stored_one_and_unknown_columns_are_ignored() {
        let pool = migrated_pool().await;
        sqlx::query(
            "INSERT INTO local_webhooks (id, url, secret, created_at, updated_at)
             VALUES ('hook', 'http://127.0.0.1/a', 'kept', '', '')",
        )
        .execute(&pool)
        .await
        .unwrap();
        let webhooks = table("local_webhooks");
        let mut import = PortableImport::begin(&pool, &[]).await.unwrap();
        let columns = import.columns(webhooks).await.unwrap();
        let mut incoming = row(&[
            ("id", "hook"),
            ("url", "http://127.0.0.1/b"),
            ("secret", REDACTED_MARKER),
            ("created_at", ""),
            ("updated_at", ""),
            ("id) VALUES (1); --", "x"),
        ]);
        assert_eq!(import.write_row(&columns, &incoming).await.unwrap(), 1);
        incoming.remove("id");
        assert_eq!(
            import.write_row(&columns, &incoming).await.unwrap_err(),
            "import local_webhooks: row without id"
        );
        import.commit().await.unwrap();

        let rows = export_table(&pool, webhooks).await.unwrap();
        assert_eq!(rows[0]["url"].as_deref(), Some("http://127.0.0.1/b"));
        assert_eq!(rows[0]["secret"].as_deref(), Some(REDACTED_MARKER));
        let secret: String = sqlx::query_scalar("SELECT secret FROM local_webhooks")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(secret, "kept");
    }

    #[tokio::test]
    async fn a_local_feed_permission_is_withdrawn() {
        let pool = migrated_pool().await;
        seed_login(&pool).await;
        sqlx::query("UPDATE accounts SET feed_local_origin = 'http://192.168.1.5'")
            .execute(&pool)
            .await
            .unwrap();
        import_accounts(&pool, &[account_row("account", &[])])
            .await
            .unwrap();
        let origin: Option<String> = sqlx::query_scalar("SELECT feed_local_origin FROM accounts")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(origin, None);
    }
}
