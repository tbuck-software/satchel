//! The tables of the portable platform export, and the only SQL that reads and
//! writes them.
//!
//! Table names are the constants below and column names come from the schema,
//! so no identifier in a statement is ever taken from an export file.
//!
//! `accounts.config` travels as stored: redacted, or the ciphertext itself.
//! Nothing here decrypts it or builds a new one.

use std::collections::BTreeMap;

use sqlx::{Executor, Row, Sqlite, SqliteConnection, SqlitePool};

/// One exported row: column name to its value as text.
pub type PortableRow = BTreeMap<String, Option<String>>;

/// Stands in for a redacted value on the way out and is recognised again on the
/// way in. A plain marker rather than an empty string: the import has to tell
/// "the exporter withheld this" from "the value really is empty".
const REDACTED_MARKER: &str = "redacted";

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
        // refresh tokens, always encrypted (`encrypt_account_config` has no
        // plaintext fallback).
        redacted_columns: &["config", "credentials_ref"],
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

/// A portable table together with its columns as the schema has them. Only
/// [`columns`] builds one.
pub struct PortableColumns {
    table: &'static PortableTable,
    names: Vec<String>,
}

/// Column names of one portable table, in schema order.
///
/// `pragma_table_info` leaves out generated and hidden columns, which is what
/// the insert wants anyway.
pub async fn columns<'e, E>(
    executor: E,
    table: &'static PortableTable,
) -> Result<PortableColumns, String>
where
    E: Executor<'e, Database = Sqlite>,
{
    let names: Vec<String> = sqlx::query_scalar("SELECT name FROM pragma_table_info(?)")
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
    Ok(PortableColumns { table, names })
}

/// Reads one table and reports how many secret values it let through
/// unredacted.
pub async fn export_table(
    pool: &SqlitePool,
    table: &'static PortableTable,
    redact_sensitive: bool,
) -> Result<(Vec<PortableRow>, usize), String> {
    let columns = columns(pool, table).await?.names;
    let selections = columns
        .iter()
        .map(|column| format!("CAST(\"{column}\" AS TEXT) AS \"{column}\""))
        .collect::<Vec<_>>()
        .join(", ");
    let sql = format!(
        "SELECT {selections} FROM {}{}",
        table.name,
        row_filter(table.name)
    );
    let rows = sqlx::query(&sql)
        .fetch_all(pool)
        .await
        .map_err(|err| err.to_string())?;
    let mut out = Vec::with_capacity(rows.len());
    let mut disclosed = 0usize;
    for row in rows {
        let mut item = BTreeMap::new();
        for column in &columns {
            let secret = table.redacted_columns.contains(&column.as_str());
            let value = if secret && redact_sensitive {
                Some(REDACTED_MARKER.to_string())
            } else {
                let stored = row
                    .try_get::<Option<String>, _>(column.as_str())
                    .map_err(|err| err.to_string())?;
                if secret && stored.is_some() {
                    disclosed += 1;
                }
                stored
            };
            item.insert(column.clone(), value);
        }
        out.push(item);
    }
    Ok((out, disclosed))
}

/// Upsert one imported row and report the rows affected.
pub async fn upsert_row(
    conn: &mut SqliteConnection,
    columns: &PortableColumns,
    row: &PortableRow,
) -> Result<u64, String> {
    let table = columns.table;
    // Only what the file and the current schema agree on. Columns an older
    // export does not carry stay out of the statement: the upsert then leaves
    // the local value alone instead of overwriting it with a default. Columns a
    // newer export carries and this schema does not are ignored.
    let present = columns
        .names
        .iter()
        .filter(|column| row.contains_key(column.as_str()))
        .map(|column| column.as_str())
        .collect::<Vec<_>>();
    for key in table.primary_key {
        if !present.contains(key) {
            return Err(format!("import {}: row without {key}", table.name));
        }
    }

    // A redacted export carries a marker where the secret was. Writing it back
    // would replace a working credential with the word "redacted", so those
    // columns are left out of the update and keep whatever is here already.
    let withheld = table
        .redacted_columns
        .iter()
        .filter(|column| {
            row.get(**column).and_then(|value| value.as_deref()) == Some(REDACTED_MARKER)
        })
        .copied()
        .collect::<Vec<_>>();
    let placeholders = std::iter::repeat_n("?", present.len())
        .collect::<Vec<_>>()
        .join(", ");
    let column_list = present.join(", ");
    let conflict_target = table.primary_key.join(", ");
    let assignments = present
        .iter()
        .filter(|column| !table.primary_key.contains(*column))
        .filter(|column| !withheld.contains(*column))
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
    let sql = format!(
        "INSERT INTO {} ({column_list}) VALUES ({placeholders}) ON CONFLICT({conflict_target}) {conflict_action}",
        table.name
    );
    let mut query = sqlx::query(&sql);
    for column in &present {
        // Rows that do not exist locally have nothing to keep. They get an
        // empty value rather than the marker: the account is visibly
        // unconfigured instead of carrying a password-shaped string.
        let value = if withheld.contains(column) {
            Some("")
        } else {
            row.get(*column).and_then(|value| value.as_deref())
        };
        query = query.bind(value);
    }
    let result = query
        .execute(conn)
        .await
        .map_err(|err| format!("import {}: {err}", table.name))?;
    Ok(result.rows_affected())
}

/// Withdraw the permission to read a feed from a local address.
pub async fn forget_feed_local_origin(
    conn: &mut SqliteConnection,
    account_id: Option<&str>,
) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE accounts SET feed_local_origin = NULL WHERE id = ?")
        .bind(account_id)
        .execute(conn)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn migrated_pool() -> SqlitePool {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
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

            let exported = columns(&pool, table)
                .await
                .unwrap_or_else(|err| panic!("{err}"))
                .names;
            assert_eq!(exported, schema, "exported columns of {}", table.name);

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
        let columns = columns(&pool, webhooks).await.unwrap();
        let mut conn = pool.acquire().await.unwrap();
        let mut incoming = row(&[
            ("id", "hook"),
            ("url", "http://127.0.0.1/b"),
            ("secret", REDACTED_MARKER),
            ("created_at", ""),
            ("updated_at", ""),
            ("id) VALUES (1); --", "x"),
        ]);
        assert_eq!(upsert_row(&mut conn, &columns, &incoming).await.unwrap(), 1);
        incoming.remove("id");
        assert_eq!(
            upsert_row(&mut conn, &columns, &incoming)
                .await
                .unwrap_err(),
            "import local_webhooks: row without id"
        );
        drop(conn);

        let (rows, disclosed) = export_table(&pool, webhooks, true).await.unwrap();
        assert_eq!(disclosed, 0);
        assert_eq!(rows[0]["url"].as_deref(), Some("http://127.0.0.1/b"));
        assert_eq!(rows[0]["secret"].as_deref(), Some(REDACTED_MARKER));
        let (rows, disclosed) = export_table(&pool, webhooks, false).await.unwrap();
        assert_eq!(disclosed, 1);
        assert_eq!(rows[0]["secret"].as_deref(), Some("kept"));
    }

    #[tokio::test]
    async fn a_local_feed_permission_is_withdrawn() {
        let pool = migrated_pool().await;
        sqlx::query(
            "INSERT INTO accounts
             (id, display_name, email, provider, config, credentials_ref, created_at, updated_at,
              feed_local_origin)
             VALUES ('feed', 'Feed', 'http://192.168.1.5/f', 'rss', '{}', 'ref', '', '',
                     'http://192.168.1.5')",
        )
        .execute(&pool)
        .await
        .unwrap();
        let mut conn = pool.acquire().await.unwrap();
        forget_feed_local_origin(&mut conn, Some("feed"))
            .await
            .unwrap();
        let origin: Option<String> = sqlx::query_scalar("SELECT feed_local_origin FROM accounts")
            .fetch_one(&mut *conn)
            .await
            .unwrap();
        assert_eq!(origin, None);
    }
}
