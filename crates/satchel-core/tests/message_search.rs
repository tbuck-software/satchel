use sqlx::sqlite::SqlitePoolOptions;
use sqlx::SqlitePool;

use satchel_core::db::data_repairs::{is_pending, run_repair, CC_INDEX};
use satchel_core::db::messages::{
    plan_remote_search, MessageSearchRepository, RemoteAccount, RemoteDialect, RemoteRequest,
    RemoteSearch, SearchQuery,
};
use satchel_core::db::threads::{ThreadListRequest, ThreadListScope, ThreadRepository};

async fn pool() -> SqlitePool {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .expect("memory db");
    sqlx::migrate!("./src/db/migrations")
        .run(&pool)
        .await
        .expect("migrations");
    pool
}

async fn seed_account(pool: &SqlitePool) {
    sqlx::query(
        "INSERT INTO accounts (id, display_name, email, provider, config, credentials_ref, sync_state, color, is_active, created_at, updated_at)
         VALUES ('acc-1', 'Me', 'me@example.com', 'imap', '{}', '', '{}', '#000', 1, '2026-01-01', '2026-01-01')",
    )
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO folders (id, account_id, name, full_path, folder_type, remote_id, message_count, unread_count, sync_enabled, sort_order, created_at, updated_at)
         VALUES ('fld-inbox', 'acc-1', 'Inbox', 'INBOX', 'inbox', 'INBOX', 0, 0, 1, 0, '2026-01-01', '2026-01-01')",
    )
    .execute(pool)
    .await
    .unwrap();
}

struct SeedMessage<'a> {
    id: &'a str,
    subject: &'a str,
    body_text: &'a str,
    from_name: &'a str,
    from_address: &'a str,
    to_addresses: &'a str,
    cc_addresses: Option<&'a str>,
    date: &'a str,
    is_read: bool,
    /// Defaults to a fresh thread per message (`th-<id>`).
    thread_id: Option<&'a str>,
}

impl Default for SeedMessage<'_> {
    fn default() -> Self {
        Self {
            id: "m-1",
            subject: "Subject",
            body_text: "Body",
            from_name: "Sender",
            from_address: "sender@example.com",
            to_addresses: r#"["me@example.com"]"#,
            cc_addresses: None,
            date: "2026-01-01T00:00:00Z",
            is_read: true,
            thread_id: None,
        }
    }
}

async fn seed_message(pool: &SqlitePool, message: SeedMessage<'_>) {
    let thread_id = message
        .thread_id
        .map(str::to_string)
        .unwrap_or_else(|| format!("th-{}", message.id));
    sqlx::query(
        "INSERT OR IGNORE INTO threads (id, account_id, subject, last_message_date, message_count, unread_count, has_attachments, participants, snippet, workflow_state, workflow_changed_at, created_at, updated_at)
         VALUES (?, 'acc-1', ?, ?, 1, 0, 0, '[]', '', 'inbox', '2026-01-01', '2026-01-01', '2026-01-01')",
    )
    .bind(&thread_id)
    .bind(message.subject)
    .bind(message.date)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO messages (id, account_id, folder_id, thread_id, message_id_header, from_address, from_name, to_addresses, cc_addresses, subject, date, body_text, snippet, is_read, is_starred, is_draft, is_sent, has_attachments, created_at, updated_at)
         VALUES (?, 'acc-1', 'fld-inbox', ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 0, 0, 0, 0, '2026-01-01', '2026-01-01')",
    )
    .bind(message.id)
    .bind(&thread_id)
    .bind(format!("<{}@example.com>", message.id))
    .bind(message.from_address)
    .bind(message.from_name)
    .bind(message.to_addresses)
    .bind(message.cc_addresses)
    .bind(message.subject)
    .bind(message.date)
    .bind(message.body_text)
    .bind(message.body_text)
    .bind(message.is_read)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE threads
         SET last_message_date = (
                 SELECT MAX(date) FROM messages WHERE thread_id = ?
             ),
             message_count = (
                 SELECT COUNT(*) FROM messages WHERE thread_id = ?
             ),
             unread_count = (
                 SELECT COUNT(*) FROM messages WHERE thread_id = ? AND is_read = 0
             )
         WHERE id = ?",
    )
    .bind(&thread_id)
    .bind(&thread_id)
    .bind(&thread_id)
    .bind(&thread_id)
    .execute(pool)
    .await
    .unwrap();
}

fn query(raw: &str) -> SearchQuery {
    SearchQuery {
        query: raw.to_string(),
        account_id: None,
        limit: None,
        cursor: None,
        list_scope: None,
    }
}

#[tokio::test]
async fn prefix_matches_partial_last_term() {
    let pool = pool().await;
    seed_account(&pool).await;
    seed_message(
        &pool,
        SeedMessage {
            subject: "Rechnung März",
            ..Default::default()
        },
    )
    .await;

    let hits = MessageSearchRepository::new(&pool)
        .search(&query("rechn"))
        .await
        .unwrap()
        .hits;
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].subject, "Rechnung März");
}

#[tokio::test]
async fn umlaut_prefix_matches_diacritic_terms() {
    let pool = pool().await;
    seed_account(&pool).await;
    seed_message(
        &pool,
        SeedMessage {
            subject: "Rechnung März",
            ..Default::default()
        },
    )
    .await;

    // remove_diacritics 2 normalizes index and query alike.
    for raw in ["mä", "ma", "märz", "marz"] {
        let hits = MessageSearchRepository::new(&pool)
            .search(&query(raw))
            .await
            .unwrap()
            .hits;
        assert_eq!(hits.len(), 1, "expected {raw:?} to match");
    }
}

#[tokio::test]
async fn ranks_subject_matches_above_body_matches() {
    let pool = pool().await;
    seed_account(&pool).await;
    // Same date on purpose: this test isolates the bm25 column weighting; the
    // age-penalty tradeoff is covered by
    // `recent_sender_match_outranks_stale_subject_match`.
    seed_message(
        &pool,
        SeedMessage {
            id: "m-subject",
            subject: "Rechnung Dezember",
            body_text: "Viele Grüße",
            date: "2026-01-01T00:00:00Z",
            ..Default::default()
        },
    )
    .await;
    seed_message(
        &pool,
        SeedMessage {
            id: "m-body",
            subject: "Kurze Frage",
            body_text: "Die Rechnung kommt später",
            date: "2026-01-01T00:00:00Z",
            ..Default::default()
        },
    )
    .await;

    let hits = MessageSearchRepository::new(&pool)
        .search(&query("rechnung"))
        .await
        .unwrap()
        .hits;
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].id, "m-subject");
    assert_eq!(hits[1].id, "m-body");
}

#[tokio::test]
async fn indexes_recipient_addresses() {
    let pool = pool().await;
    seed_account(&pool).await;
    seed_message(
        &pool,
        SeedMessage {
            subject: "Ohne Treffer im Betreff",
            body_text: "Ohne Treffer im Text",
            to_addresses: r#"["anna@example.com"]"#,
            ..Default::default()
        },
    )
    .await;

    // Proves both the 0036 rebuild (column exists) and the insert trigger.
    let hits = MessageSearchRepository::new(&pool)
        .search(&query("anna"))
        .await
        .unwrap()
        .hits;
    assert_eq!(hits.len(), 1);
}

#[tokio::test]
async fn punctuation_only_terms_return_empty_not_error() {
    let pool = pool().await;
    seed_account(&pool).await;
    seed_message(
        &pool,
        SeedMessage {
            is_read: false,
            ..Default::default()
        },
    )
    .await;

    // Tokenizes to nothing: must short-circuit, not raise an FTS syntax error.
    let hits = MessageSearchRepository::new(&pool)
        .search(&query("@@@"))
        .await
        .unwrap()
        .hits;
    assert!(hits.is_empty());

    // With an operator present the filter branch still runs.
    let hits = MessageSearchRepository::new(&pool)
        .search(&query("@@@ is:unread"))
        .await
        .unwrap()
        .hits;
    assert_eq!(hits.len(), 1);
}

#[tokio::test]
async fn operator_only_queries_order_by_date_desc() {
    let pool = pool().await;
    seed_account(&pool).await;
    seed_message(
        &pool,
        SeedMessage {
            id: "m-old",
            is_read: false,
            date: "2026-01-01T00:00:00Z",
            ..Default::default()
        },
    )
    .await;
    seed_message(
        &pool,
        SeedMessage {
            id: "m-new",
            is_read: false,
            date: "2026-03-01T00:00:00Z",
            ..Default::default()
        },
    )
    .await;

    let hits = MessageSearchRepository::new(&pool)
        .search(&query("is:unread"))
        .await
        .unwrap()
        .hits;
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].id, "m-new");
    assert_eq!(hits[1].id, "m-old");
}

#[tokio::test]
async fn unread_flag_keeps_one_newest_unread_hit_per_thread() {
    let pool = pool().await;
    seed_account(&pool).await;
    seed_message(
        &pool,
        SeedMessage {
            id: "m-unread-old",
            is_read: false,
            date: "2026-01-01T00:00:00Z",
            thread_id: Some("th-shared"),
            ..Default::default()
        },
    )
    .await;
    seed_message(
        &pool,
        SeedMessage {
            id: "m-unread-new",
            is_read: false,
            date: "2026-02-01T00:00:00Z",
            thread_id: Some("th-shared"),
            ..Default::default()
        },
    )
    .await;
    seed_message(
        &pool,
        SeedMessage {
            id: "m-read-latest",
            is_read: true,
            date: "2026-03-01T00:00:00Z",
            thread_id: Some("th-shared"),
            ..Default::default()
        },
    )
    .await;

    let hits = MessageSearchRepository::new(&pool)
        .search(&query("is:unread"))
        .await
        .unwrap()
        .hits;
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].id, "m-unread-new");
}

#[tokio::test]
async fn attachment_flag_keeps_one_newest_hit_per_matching_thread() {
    let pool = pool().await;
    seed_account(&pool).await;
    seed_message(
        &pool,
        SeedMessage {
            id: "m-attachment-old",
            date: "2026-01-01T00:00:00Z",
            thread_id: Some("th-shared"),
            ..Default::default()
        },
    )
    .await;
    seed_message(
        &pool,
        SeedMessage {
            id: "m-newest",
            date: "2026-02-01T00:00:00Z",
            thread_id: Some("th-shared"),
            ..Default::default()
        },
    )
    .await;
    sqlx::query("UPDATE messages SET has_attachments = 1 WHERE id = 'm-attachment-old'")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE threads SET has_attachments = 1 WHERE id = 'th-shared'")
        .execute(&pool)
        .await
        .unwrap();

    let hits = MessageSearchRepository::new(&pool)
        .search(&query("has:attachment"))
        .await
        .unwrap()
        .hits;
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].id, "m-newest");
}

#[tokio::test]
async fn snippet_markers_survive_transport() {
    let pool = pool().await;
    seed_account(&pool).await;
    seed_message(
        &pool,
        SeedMessage {
            subject: "Kurze Frage",
            body_text: "Die Rechnung für den März liegt bei",
            ..Default::default()
        },
    )
    .await;

    let hits = MessageSearchRepository::new(&pool)
        .search(&query("rechnung"))
        .await
        .unwrap()
        .hits;
    assert_eq!(hits.len(), 1);
    assert!(
        hits[0].snippet.contains("\u{1}Rechnung\u{2}"),
        "expected marked match in {:?}",
        hits[0].snippet
    );
}

#[tokio::test]
async fn reports_ignored_operator_values_as_warnings() {
    let pool = pool().await;
    seed_account(&pool).await;
    seed_message(
        &pool,
        SeedMessage {
            subject: "Rechnung",
            ..Default::default()
        },
    )
    .await;

    // Unknown in: value: ignored as a filter, but reported.
    let response = MessageSearchRepository::new(&pool)
        .search(&query("in:xyz rechnung"))
        .await
        .unwrap();
    assert_eq!(response.hits.len(), 1);
    assert_eq!(response.warnings.len(), 1);
    assert_eq!(response.warnings[0].operator, "in");
    assert_eq!(response.warnings[0].value, "xyz");

    // Alone it constrains nothing: empty result, but the warning explains why.
    let response = MessageSearchRepository::new(&pool)
        .search(&query("in:xyz"))
        .await
        .unwrap();
    assert!(response.hits.is_empty());
    assert_eq!(response.warnings.len(), 1);
}

#[tokio::test]
async fn excludes_negated_terms() {
    let pool = pool().await;
    seed_account(&pool).await;
    seed_message(
        &pool,
        SeedMessage {
            id: "m-zoom",
            subject: "Zoom-Meeting von Beispielfirma",
            from_name: "Mara Vogel",
            ..Default::default()
        },
    )
    .await;
    seed_message(
        &pool,
        SeedMessage {
            id: "m-plain",
            subject: "Angebot Website-Relaunch",
            from_name: "Mara Vogel",
            ..Default::default()
        },
    )
    .await;

    let hits = MessageSearchRepository::new(&pool)
        .search(&query("mara -zoom"))
        .await
        .unwrap()
        .hits;
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].id, "m-plain");

    // Exclusions alone are unbounded: no constraint, no result.
    let response = MessageSearchRepository::new(&pool)
        .search(&query("-zoom"))
        .await
        .unwrap();
    assert!(response.hits.is_empty());
}

#[tokio::test]
async fn recent_sender_match_outranks_stale_subject_match() {
    let pool = pool().await;
    seed_account(&pool).await;
    // Strong subject match, but two years old.
    seed_message(
        &pool,
        SeedMessage {
            id: "m-old",
            subject: "Zoom-Meeting von Beispielfirma | Mara Vogel",
            from_name: "Mara Vogel",
            date: "2024-07-01T00:00:00Z",
            ..Default::default()
        },
    )
    .await;
    // Weaker match (sender only), but from last week.
    seed_message(
        &pool,
        SeedMessage {
            id: "m-new",
            subject: "Kurze Frage zum Angebot",
            from_name: "Mara Vogel",
            date: "2026-07-17T00:00:00Z",
            ..Default::default()
        },
    )
    .await;

    let hits = MessageSearchRepository::new(&pool)
        .search(&query("mara"))
        .await
        .unwrap()
        .hits;
    assert_eq!(hits.len(), 2);
    assert_eq!(
        hits[0].id, "m-new",
        "the age penalty must lift last week's mail above a two-year-old subject match"
    );
}

#[tokio::test]
async fn collapses_hits_to_the_best_one_per_thread() {
    let pool = pool().await;
    seed_account(&pool).await;
    for (id, date) in [
        ("m-a1", "2026-01-01T00:00:00Z"),
        ("m-a2", "2026-02-01T00:00:00Z"),
        ("m-a3", "2026-03-01T00:00:00Z"),
    ] {
        seed_message(
            &pool,
            SeedMessage {
                id,
                subject: "Rechnung Projekt Alpha",
                date,
                thread_id: Some("th-shared"),
                ..Default::default()
            },
        )
        .await;
    }
    seed_message(
        &pool,
        SeedMessage {
            id: "m-other",
            subject: "Rechnung Projekt Beta",
            date: "2026-01-15T00:00:00Z",
            ..Default::default()
        },
    )
    .await;

    let hits = MessageSearchRepository::new(&pool)
        .search(&query("rechnung"))
        .await
        .unwrap()
        .hits;
    // One hit for the three-message thread, one for the other thread.
    assert_eq!(hits.len(), 2);
    let thread_ids: Vec<&str> = hits.iter().map(|hit| hit.thread_id.as_str()).collect();
    assert!(thread_ids.contains(&"th-shared"));
    assert!(thread_ids.contains(&"th-m-other"));
}

#[tokio::test]
async fn fts_survives_flag_updates_and_tracks_content_updates() {
    let pool = pool().await;
    seed_account(&pool).await;
    seed_message(
        &pool,
        SeedMessage {
            subject: "Rechnung März",
            ..Default::default()
        },
    )
    .await;

    // Flag flip: must not touch (or corrupt) the index.
    sqlx::query("UPDATE messages SET is_read = 0 WHERE id = 'm-1'")
        .execute(&pool)
        .await
        .unwrap();
    let hits = MessageSearchRepository::new(&pool)
        .search(&query("rechnung"))
        .await
        .unwrap()
        .hits;
    assert_eq!(hits.len(), 1);

    // Content update: index must follow.
    sqlx::query("UPDATE messages SET subject = 'Angebot April' WHERE id = 'm-1'")
        .execute(&pool)
        .await
        .unwrap();
    let old_hits = MessageSearchRepository::new(&pool)
        .search(&query("rechnung"))
        .await
        .unwrap()
        .hits;
    // Body still contains the default text only; subject term must be gone.
    assert!(old_hits.is_empty());
    let new_hits = MessageSearchRepository::new(&pool)
        .search(&query("angebot"))
        .await
        .unwrap()
        .hits;
    assert_eq!(new_hits.len(), 1);
}

#[tokio::test]
async fn search_projection_tracks_message_lifecycle() {
    let pool = pool().await;
    seed_account(&pool).await;
    seed_message(&pool, SeedMessage::default()).await;

    let projected: (String, String, String) = sqlx::query_as(
        "SELECT message_id, thread_id, date
         FROM message_search_projection
         WHERE message_id = 'm-1'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(projected.0, "m-1");
    assert_eq!(projected.1, "th-m-1");
    assert_eq!(projected.2, "2026-01-01T00:00:00Z");

    sqlx::query("UPDATE messages SET date = '2026-02-01T00:00:00Z' WHERE id = 'm-1'")
        .execute(&pool)
        .await
        .unwrap();
    let projected_date: String =
        sqlx::query_scalar("SELECT date FROM message_search_projection WHERE message_id = 'm-1'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(projected_date, "2026-02-01T00:00:00Z");

    sqlx::query("DELETE FROM messages WHERE id = 'm-1'")
        .execute(&pool)
        .await
        .unwrap();
    let remaining: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM message_search_projection WHERE message_id = 'm-1'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(remaining, 0);
}

#[tokio::test]
async fn quoted_phrases_match_adjacent_words_only() {
    let pool = pool().await;
    seed_account(&pool).await;
    seed_message(
        &pool,
        SeedMessage {
            id: "m-phrase",
            body_text: "Das Zoom Meeting beginnt gleich",
            ..Default::default()
        },
    )
    .await;
    seed_message(
        &pool,
        SeedMessage {
            id: "m-scattered",
            body_text: "Zoom ist toll. Das Meeting fällt aus.",
            ..Default::default()
        },
    )
    .await;

    // Unquoted: both words anywhere → two hits.
    let hits = MessageSearchRepository::new(&pool)
        .search(&query("zoom meeting"))
        .await
        .unwrap()
        .hits;
    assert_eq!(hits.len(), 2);

    // Quoted: adjacent words only → one hit.
    let hits = MessageSearchRepository::new(&pool)
        .search(&query("\"zoom meeting\""))
        .await
        .unwrap()
        .hits;
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].id, "m-phrase");
}

#[tokio::test]
async fn from_operator_matches_display_names() {
    let pool = pool().await;
    seed_account(&pool).await;
    seed_message(
        &pool,
        SeedMessage {
            from_name: "Mara Vogel | Beispielfirma",
            from_address: "mara@example.com",
            ..Default::default()
        },
    )
    .await;

    let hits = MessageSearchRepository::new(&pool)
        .search(&query("from:\"Mara Vogel\""))
        .await
        .unwrap()
        .hits;
    assert_eq!(hits.len(), 1);
}
#[tokio::test]
async fn from_operator_matches_full_address_exactly_and_fragments_loosely() {
    let pool = pool().await;
    seed_account(&pool).await;
    seed_message(
        &pool,
        SeedMessage {
            id: "m-gabi",
            from_name: "Mara Vogel",
            from_address: "Mara.Vogel@town.example",
            ..Default::default()
        },
    )
    .await;
    seed_message(
        &pool,
        SeedMessage {
            id: "m-other",
            from_name: "Other",
            from_address: "other@example.com",
            ..Default::default()
        },
    )
    .await;

    // Full address, different casing → exact NOCASE match.
    let hits = MessageSearchRepository::new(&pool)
        .search(&query("from:mara.vogel@town.example"))
        .await
        .unwrap()
        .hits;
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].id, "m-gabi");

    // Name fragment → LIKE fallback still works.
    let hits = MessageSearchRepository::new(&pool)
        .search(&query("from:vogel"))
        .await
        .unwrap()
        .hits;
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].id, "m-gabi");
}

async fn search_ids(pool: &SqlitePool, raw: &str) -> Vec<String> {
    let mut ids: Vec<String> = MessageSearchRepository::new(pool)
        .search(&query(raw))
        .await
        .unwrap()
        .hits
        .into_iter()
        .map(|hit| hit.id)
        .collect();
    ids.sort();
    ids
}

async fn seed_recipients(pool: &SqlitePool, field: &str) {
    for (id, list) in [
        ("m-ann", r#"["ann@example.com"]"#),
        ("m-ann-meier", r#"["Ann Meier <ann.meier@example.com>"]"#),
        ("m-joann", r#"["joann@example.com"]"#),
        ("m-hoffmann", r#"["hoffmann@example.com"]"#),
    ] {
        let mut message = SeedMessage {
            id,
            ..Default::default()
        };
        if field == "to" {
            message.to_addresses = list;
        } else {
            message.cc_addresses = Some(list);
        }
        seed_message(pool, message).await;
    }
}

async fn finish_cc_backfill(pool: &SqlitePool) {
    run_repair(pool, &CC_INDEX, 2, None, |_| {}).await.unwrap();
    assert!(!is_pending(pool, &CC_INDEX).await.unwrap());
}

#[tokio::test]
async fn to_operator_matches_whole_address_parts_and_names() {
    let pool = pool().await;
    seed_account(&pool).await;
    seed_recipients(&pool, "to").await;

    assert_eq!(search_ids(&pool, "to:ann").await, ["m-ann", "m-ann-meier"]);
    assert_eq!(search_ids(&pool, "to:ann@example.com").await, ["m-ann"]);
    assert_eq!(search_ids(&pool, "to:\"Ann Meier\"").await, ["m-ann-meier"]);
    // Next to free text, where messages_fts already drives the outer query.
    assert_eq!(
        search_ids(&pool, "body to:ann").await,
        ["m-ann", "m-ann-meier"]
    );

    // What the old substring filter returned for the same operator.
    let like_hits: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM messages WHERE to_addresses LIKE '%ann%'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(like_hits, 4);
}

#[tokio::test]
async fn cc_operator_matches_whole_address_parts_once_indexed() {
    let pool = pool().await;
    seed_account(&pool).await;
    seed_recipients(&pool, "cc").await;

    // While the backfill is pending the index is incomplete: substring match.
    assert!(is_pending(&pool, &CC_INDEX).await.unwrap());
    assert_eq!(search_ids(&pool, "cc:ann").await.len(), 4);

    finish_cc_backfill(&pool).await;

    assert_eq!(search_ids(&pool, "cc:ann").await, ["m-ann", "m-ann-meier"]);
    assert_eq!(search_ids(&pool, "cc:joann").await, ["m-joann"]);
    assert!(search_ids(&pool, "cc:@").await.is_empty());
}

#[tokio::test]
async fn cc_backfill_indexes_rows_stored_before_the_migration() {
    let pool = pool().await;
    seed_account(&pool).await;
    seed_recipients(&pool, "cc").await;
    // A database migrated with rows already in it: the triggers never saw them.
    sqlx::query("DELETE FROM message_cc_fts")
        .execute(&pool)
        .await
        .unwrap();

    finish_cc_backfill(&pool).await;

    let indexed: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM message_cc_fts WHERE message_cc_fts MATCH 'example'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(indexed, 4);
    assert_eq!(search_ids(&pool, "cc:ann").await, ["m-ann", "m-ann-meier"]);
}

#[tokio::test]
async fn cc_index_follows_updates_and_deletes() {
    let pool = pool().await;
    seed_account(&pool).await;
    seed_recipients(&pool, "cc").await;
    finish_cc_backfill(&pool).await;

    sqlx::query("UPDATE messages SET cc_addresses = '[\"ann@example.com\"]' WHERE id = 'm-joann'")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM messages WHERE id = 'm-ann'")
        .execute(&pool)
        .await
        .unwrap();

    assert_eq!(
        search_ids(&pool, "cc:ann").await,
        ["m-ann-meier", "m-joann"]
    );
    assert!(search_ids(&pool, "cc:joann").await.is_empty());
}

#[tokio::test]
async fn pages_all_search_branches_without_duplicate_threads() {
    let pool = pool().await;
    seed_account(&pool).await;
    for index in 0..67 {
        let id = format!("page-{index:03}");
        seed_message(
            &pool,
            SeedMessage {
                id: &id,
                subject: "Pagination",
                body_text: if index % 2 == 0 {
                    "Body"
                } else {
                    "Body with more words to vary relevance weights"
                },
                date: if index % 3 == 0 {
                    "2026-02-01T00:00:00Z"
                } else {
                    "2026-01-01T00:00:00Z"
                },
                is_read: false,
                ..Default::default()
            },
        )
        .await;
    }
    seed_message(
        &pool,
        SeedMessage {
            id: "duplicate-thread-message",
            thread_id: Some("th-page-000"),
            subject: "Pagination",
            is_read: false,
            ..Default::default()
        },
    )
    .await;
    for raw in [
        "Pagination",
        "subject:Pagination",
        "is:unread",
        "Pagination is:unread",
    ] {
        let repository = MessageSearchRepository::new(&pool);
        let mut input = query(raw);
        let first = repository.search(&input).await.unwrap();
        assert_eq!(first.hits.len(), 50, "{raw}");
        assert!(first.has_more, "{raw}");
        input.cursor = first.next_cursor;
        let second = repository.search(&input).await.unwrap();
        assert_eq!(second.hits.len(), 17, "{raw}");
        assert!(!second.has_more, "{raw}");
        assert!(second.next_cursor.is_none());
        let ids = first
            .hits
            .iter()
            .chain(&second.hits)
            .map(|hit| &hit.thread_id)
            .collect::<std::collections::HashSet<_>>();
        assert_eq!(ids.len(), 67, "{raw}");
        input.cursor = None;
        input.account_id = Some("acc-1".into());
        let repeated = repository.search(&input).await.unwrap();
        assert_eq!(
            first.hits.iter().map(|hit| &hit.id).collect::<Vec<_>>(),
            repeated.hits.iter().map(|hit| &hit.id).collect::<Vec<_>>()
        );
        input.account_id = Some("missing-account".into());
        let missing = repository.search(&input).await.unwrap();
        assert!(missing.hits.is_empty());
        assert!(!missing.has_more);
        assert!(missing.next_cursor.is_none());
    }
}

#[tokio::test]
async fn flag_cursor_uses_thread_sort_date_when_a_newer_draft_is_displayed() {
    let pool = pool().await;
    seed_account(&pool).await;
    seed_message(
        &pool,
        SeedMessage {
            id: "older",
            date: "2026-01-01T00:00:00Z",
            ..Default::default()
        },
    )
    .await;
    seed_message(
        &pool,
        SeedMessage {
            id: "newer",
            date: "2026-02-01T00:00:00Z",
            ..Default::default()
        },
    )
    .await;
    seed_message(
        &pool,
        SeedMessage {
            id: "draft",
            thread_id: Some("th-newer"),
            date: "2026-03-01T00:00:00Z",
            ..Default::default()
        },
    )
    .await;
    sqlx::query("UPDATE messages SET is_draft = 1 WHERE id = 'draft'")
        .execute(&pool)
        .await
        .unwrap();
    let mut tx = pool.begin().await.unwrap();
    satchel_core::db::threads::refresh_thread_projections_tx(&mut tx, &["th-newer".into()])
        .await
        .unwrap();
    tx.commit().await.unwrap();
    sqlx::query("UPDATE threads SET is_starred = 1, has_attachments = 1")
        .execute(&pool)
        .await
        .unwrap();
    for raw in ["is:starred", "has:attachment"] {
        let repository = MessageSearchRepository::new(&pool);
        let mut input = query(raw);
        input.limit = Some(1);
        let first = repository.search(&input).await.unwrap();
        assert_eq!(first.hits[0].id, "draft");
        assert_eq!(
            first.next_cursor.as_ref().unwrap().date,
            "2026-02-01T00:00:00Z"
        );
        input.cursor = first.next_cursor;
        let second = repository.search(&input).await.unwrap();
        assert_eq!(second.hits[0].id, "older");
        assert!(!second.has_more);
    }
}

#[tokio::test]
async fn every_branch_hydrates_display_columns_for_the_final_page() {
    let pool = pool().await;
    seed_account(&pool).await;
    sqlx::query(
        "INSERT INTO folders (id, account_id, name, full_path, folder_type, remote_id, message_count, unread_count, sync_enabled, sort_order, created_at, updated_at)
         VALUES ('fld-trash', 'acc-1', 'Trash', 'Trash', 'trash', 'Trash', 0, 0, 1, 1, '2026-01-01', '2026-01-01')",
    )
    .execute(&pool)
    .await
    .unwrap();
    seed_message(
        &pool,
        SeedMessage {
            id: "hydrated",
            subject: "=?UTF-8?Q?Rechnung_M=C3=A4rz?=",
            body_text: "Die Rechnung liegt bei",
            from_name: "=?UTF-8?Q?J=C3=BCrgen?=",
            from_address: "juergen@example.com",
            date: "2026-03-01T00:00:00Z",
            is_read: false,
            ..Default::default()
        },
    )
    .await;
    sqlx::query(
        "UPDATE messages SET folder_id = 'fld-trash', snippet = 'Stored preview' WHERE id = 'hydrated'",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("UPDATE threads SET workflow_state = 'todo' WHERE id = 'th-hydrated'")
        .execute(&pool)
        .await
        .unwrap();

    // Unfiltered text, text with operators, and operator-only queries.
    for (raw, marked) in [
        ("rechnung", true),
        ("rechnung from:juergen", true),
        ("from:juergen subject:rechnung", false),
    ] {
        let hits = MessageSearchRepository::new(&pool)
            .search(&query(raw))
            .await
            .unwrap()
            .hits;
        assert_eq!(hits.len(), 1, "{raw}");
        let hit = &hits[0];
        assert_eq!(hit.id, "hydrated", "{raw}");
        assert_eq!(hit.thread_id, "th-hydrated", "{raw}");
        assert_eq!(hit.subject, "Rechnung März", "{raw}");
        assert_eq!(hit.from_name, "Jürgen", "{raw}");
        assert_eq!(hit.from_address, "juergen@example.com", "{raw}");
        assert_eq!(hit.date, "2026-03-01T00:00:00Z", "{raw}");
        assert!(!hit.is_read, "{raw}");
        assert_eq!(hit.workflow_state, "todo", "{raw}");
        assert_eq!(hit.folder_type, "trash", "{raw}");
        if marked {
            assert!(hit.snippet.contains("\u{1}"), "{raw}: {:?}", hit.snippet);
        } else {
            assert_eq!(hit.snippet, "Stored preview", "{raw}");
        }
    }
}

#[tokio::test]
async fn concurrent_searches_share_the_search_slot() {
    let pool = pool().await;
    seed_account(&pool).await;
    seed_message(
        &pool,
        SeedMessage {
            subject: "Quarterly report",
            ..Default::default()
        },
    )
    .await;
    let repository = MessageSearchRepository::new(&pool);
    let queries = ["report", "quarterly", "subject:report", "is:unread", "rep"].map(query);
    let results =
        futures::future::join_all(queries.iter().map(|input| repository.search(input))).await;
    let counts = results
        .into_iter()
        .map(|result| result.unwrap().hits.len())
        .collect::<Vec<_>>();
    assert_eq!(counts, vec![1, 1, 1, 0, 1]);
}

/// One message in its own folder and thread, for the list-scope tests.
async fn seed_listed(
    pool: &SqlitePool,
    (account, folder, thread, state): (&str, &str, &str, &str),
    (id, subject, date, is_read): (&str, &str, &str, bool),
) {
    sqlx::query(
        "INSERT OR IGNORE INTO threads (id, account_id, subject, last_message_date, message_count, unread_count, has_attachments, participants, snippet, workflow_state, workflow_changed_at, created_at, updated_at)
         VALUES (?, ?, ?, ?, 1, 0, 0, '[]', '', ?, '2026-01-01', '2026-01-01', '2026-01-01')",
    )
    .bind(thread)
    .bind(account)
    .bind(subject)
    .bind(date)
    .bind(state)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO messages (id, account_id, folder_id, thread_id, message_id_header, from_address, from_name, to_addresses, subject, date, body_text, snippet, is_read, is_starred, is_draft, is_sent, has_attachments, created_at, updated_at)
         VALUES (?, ?, ?, ?, ?, 'sender@example.com', 'Sender', '[]', ?, ?, 'Body', 'Body', ?, 0, 0, 0, 0, '2026-01-01', '2026-01-01')",
    )
    .bind(id)
    .bind(account)
    .bind(folder)
    .bind(thread)
    .bind(format!("<{id}@example.com>"))
    .bind(subject)
    .bind(date)
    .bind(is_read)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE threads SET
             last_message_date = (SELECT MAX(date) FROM messages WHERE thread_id = ?1),
             message_count = (SELECT COUNT(*) FROM messages WHERE thread_id = ?1),
             unread_count = (SELECT COUNT(*) FROM messages WHERE thread_id = ?1 AND is_read = 0)
         WHERE id = ?1",
    )
    .bind(thread)
    .execute(pool)
    .await
    .unwrap();
}

/// Two accounts, the second resting, and Inbox candidates that differ from
/// `in:inbox` in every way the Inbox list cares about.
async fn seed_inbox_scope(pool: &SqlitePool) {
    seed_account(pool).await;
    sqlx::raw_sql(
        "INSERT INTO accounts (id, display_name, email, provider, config, credentials_ref, sync_state, color, is_active, created_at, updated_at)
         VALUES ('acc-2', 'Work', 'work@example.com', 'imap', '{}', '', '{}', '#000', 1, '2026-01-01', '2026-01-01');
         INSERT INTO folders (id, account_id, name, full_path, folder_type, remote_id, message_count, unread_count, sync_enabled, sort_order, created_at, updated_at)
         VALUES ('fld-archive', 'acc-1', 'Archive', 'Archive', 'archive', 'Archive', 0, 0, 1, 1, '2026-01-01', '2026-01-01'),
                ('fld-child', 'acc-1', 'Receipts', 'INBOX/Receipts', 'inbox', 'INBOX/Receipts', 0, 0, 1, 2, '2026-01-01', '2026-01-01'),
                ('fld-work', 'acc-2', 'Inbox', 'INBOX', 'inbox', 'INBOX', 0, 0, 1, 0, '2026-01-01', '2026-01-01');
         INSERT INTO app_settings (key, value, updated_at)
         VALUES ('account.visibility.acc-2', '{\"mode\":\"manual\"}', '2026-01-01');",
    )
    .execute(pool)
    .await
    .unwrap();

    let inbox = |thread, state| ("acc-1", "fld-inbox", thread, state);
    seed_listed(
        pool,
        inbox("th-inbox", "inbox"),
        ("m-inbox", "Invoice one", "2026-01-02T00:00:00Z", false),
    )
    .await;
    // The Inbox is inbox *and* todo; `in:inbox` alone says only the first.
    seed_listed(
        pool,
        inbox("th-todo", "todo"),
        ("m-todo", "Invoice two", "2026-01-03T00:00:00Z", true),
    )
    .await;
    seed_listed(
        pool,
        inbox("th-done", "done"),
        ("m-done", "Invoice three", "2026-01-04T00:00:00Z", false),
    )
    .await;
    // In the inbox state, but nowhere near the inbox folder.
    seed_listed(
        pool,
        ("acc-1", "fld-archive", "th-elsewhere", "inbox"),
        ("m-elsewhere", "Invoice four", "2026-01-05T00:00:00Z", false),
    )
    .await;
    // A child folder of the inbox is not the Inbox.
    seed_listed(
        pool,
        ("acc-1", "fld-child", "th-child", "inbox"),
        ("m-child", "Invoice five", "2026-01-06T00:00:00Z", false),
    )
    .await;
    // The hit is the archived message; the thread is still in the Inbox.
    seed_listed(
        pool,
        ("acc-1", "fld-archive", "th-mixed", "inbox"),
        ("m-mixed-old", "Invoice six", "2025-12-01T00:00:00Z", false),
    )
    .await;
    seed_listed(
        pool,
        inbox("th-mixed", "inbox"),
        ("m-mixed-new", "Thanks", "2026-01-07T00:00:00Z", true),
    )
    .await;
    // A resting account stays out of a search over all accounts.
    seed_listed(
        pool,
        ("acc-2", "fld-work", "th-work", "inbox"),
        ("m-work", "Invoice seven", "2026-01-08T00:00:00Z", false),
    )
    .await;
    // Newer matches outside the Inbox, enough to bury an Inbox hit behind
    // several pages of an unscoped search.
    for index in 0..30 {
        let thread = format!("th-buried-{index:02}");
        let id = format!("m-buried-{index:02}");
        let date = format!("2026-02-{:02}T00:00:00Z", 1 + index % 28);
        seed_listed(
            pool,
            ("acc-1", "fld-inbox", &thread, "done"),
            (&id, "Invoice archived", &date, false),
        )
        .await;
    }
}

fn inbox_scope() -> ThreadListScope {
    ThreadListScope {
        mailbox_kind: Some("section".into()),
        mailbox_value: Some("inbox".into()),
        ..Default::default()
    }
}

async fn scoped_thread_ids(
    pool: &SqlitePool,
    raw: &str,
    account_id: Option<&str>,
    scope: ThreadListScope,
) -> Vec<String> {
    let mut ids = Vec::new();
    let mut cursor = None;
    loop {
        let page = MessageSearchRepository::new(pool)
            .search(&SearchQuery {
                query: raw.into(),
                account_id: account_id.map(str::to_string),
                limit: Some(2),
                cursor,
                list_scope: Some(scope.clone()),
            })
            .await
            .unwrap();
        ids.extend(page.hits.into_iter().map(|hit| hit.thread_id));
        if !page.has_more {
            break;
        }
        cursor = page.next_cursor;
    }
    ids.sort();
    ids
}

async fn listed_thread_ids(
    pool: &SqlitePool,
    account_id: Option<&str>,
    scope: ThreadListScope,
) -> Vec<String> {
    let mut ids = ThreadRepository::new(pool)
        .list(ThreadListRequest {
            account_id: account_id.map(str::to_string),
            contact_email: scope.contact_email,
            mailbox_kind: scope.mailbox_kind,
            mailbox_value: scope.mailbox_value,
            workflow_state: scope.workflow_state,
            limit: Some(1_000),
            ..Default::default()
        })
        .await
        .unwrap()
        .threads
        .into_iter()
        .map(|thread| thread.id)
        .collect::<Vec<_>>();
    ids.sort();
    ids
}

#[tokio::test]
async fn inbox_scope_finds_what_the_inbox_list_shows() {
    let pool = pool().await;
    seed_inbox_scope(&pool).await;

    let listed = listed_thread_ids(&pool, None, inbox_scope()).await;
    assert_eq!(listed, ["th-inbox", "th-mixed", "th-todo"]);

    // Free text (the ranked fast path), operators, and the thread-flag path:
    // every Inbox thread that matches, nothing else, across pages of two.
    assert_eq!(
        scoped_thread_ids(&pool, "invoice", None, inbox_scope()).await,
        listed
    );
    assert_eq!(
        scoped_thread_ids(
            &pool,
            "invoice from:sender@example.com",
            None,
            inbox_scope()
        )
        .await,
        listed
    );
    assert_eq!(
        scoped_thread_ids(&pool, "is:unread", None, inbox_scope()).await,
        ["th-inbox", "th-mixed"]
    );

    // The operator stays what it was: one workflow state, no folder.
    let operator =
        scoped_thread_ids(&pool, "invoice in:inbox", None, ThreadListScope::default()).await;
    assert!(operator.contains(&"th-elsewhere".to_string()));
    assert!(!operator.contains(&"th-todo".to_string()));
}

#[tokio::test]
async fn inbox_scope_reaches_an_inbox_hit_behind_newer_matches() {
    let pool = pool().await;
    seed_inbox_scope(&pool).await;

    let first = MessageSearchRepository::new(&pool)
        .search(&SearchQuery {
            query: "invoice".into(),
            limit: Some(3),
            list_scope: Some(inbox_scope()),
            ..Default::default()
        })
        .await
        .unwrap();
    let mut ids = first
        .hits
        .iter()
        .map(|hit| hit.thread_id.as_str())
        .collect::<Vec<_>>();
    ids.sort();
    assert_eq!(ids, ["th-inbox", "th-mixed", "th-todo"]);
    assert!(!first.has_more);
}

#[tokio::test]
async fn list_scope_keeps_resting_accounts_out_of_all_accounts() {
    let pool = pool().await;
    seed_inbox_scope(&pool).await;

    let everywhere = scoped_thread_ids(&pool, "invoice", None, inbox_scope()).await;
    assert!(!everywhere.contains(&"th-work".to_string()));
    // Asked for by name, the resting account answers, as its list does.
    assert_eq!(
        scoped_thread_ids(&pool, "invoice", Some("acc-2"), inbox_scope()).await,
        ["th-work"]
    );
    assert_eq!(
        listed_thread_ids(&pool, Some("acc-2"), inbox_scope()).await,
        ["th-work"]
    );
}

#[tokio::test]
async fn list_scope_follows_folders_and_workflow_lists() {
    let pool = pool().await;
    seed_inbox_scope(&pool).await;

    for scope in [
        ThreadListScope {
            mailbox_kind: Some("folder".into()),
            mailbox_value: Some("INBOX/Receipts".into()),
            ..Default::default()
        },
        ThreadListScope {
            mailbox_kind: Some("section".into()),
            mailbox_value: Some("archive".into()),
            ..Default::default()
        },
        ThreadListScope {
            workflow_state: Some("todo".into()),
            ..Default::default()
        },
        ThreadListScope {
            contact_email: Some("Sender@Example.com".into()),
            ..Default::default()
        },
    ] {
        // Every seeded thread mentions an invoice, so the hits are the list.
        let listed = listed_thread_ids(&pool, Some("acc-1"), scope.clone()).await;
        assert!(!listed.is_empty(), "{scope:?}");
        assert_eq!(
            scoped_thread_ids(&pool, "invoice", Some("acc-1"), scope.clone()).await,
            listed,
            "{scope:?}"
        );
    }
}

#[tokio::test]
async fn later_scope_finds_snoozed_and_waiting_mail_like_the_later_list() {
    let pool = pool().await;
    seed_inbox_scope(&pool).await;
    for (thread, state, date) in [
        ("th-snoozed", "snoozed", "2026-03-01T00:00:00Z"),
        ("th-waiting", "waiting", "2026-03-02T00:00:00Z"),
        ("th-aside", "aside", "2026-03-03T00:00:00Z"),
    ] {
        seed_listed(
            &pool,
            ("acc-1", "fld-inbox", thread, state),
            (&format!("m-{thread}"), "Invoice later", date, false),
        )
        .await;
    }
    let later = ThreadListScope {
        workflow_state: Some("later".into()),
        ..Default::default()
    };

    let listed = listed_thread_ids(&pool, Some("acc-1"), later.clone()).await;
    assert_eq!(listed, ["th-snoozed", "th-waiting"]);
    assert_eq!(
        scoped_thread_ids(&pool, "invoice", Some("acc-1"), later.clone()).await,
        listed
    );
    // The flag-only and operator paths narrow the same way.
    assert_eq!(
        scoped_thread_ids(&pool, "is:unread", Some("acc-1"), later.clone()).await,
        listed
    );
    assert_eq!(
        scoped_thread_ids(&pool, "from:sender@example.com", Some("acc-1"), later).await,
        listed
    );
}

async fn seed_attachment(pool: &SqlitePool, message_id: &str, filename: &str, size: i64) {
    sqlx::query(
        "INSERT INTO attachments (id, message_id, filename, content_type, size, created_at)
         VALUES (?, ?, ?, 'application/octet-stream', ?, '2026-01-01')",
    )
    .bind(format!("att-{message_id}-{filename}"))
    .bind(message_id)
    .bind(filename)
    .bind(size)
    .execute(pool)
    .await
    .unwrap();
}

async fn seed_operator_fixture() -> SqlitePool {
    let pool = pool().await;
    seed_account(&pool).await;
    sqlx::query(
        "INSERT INTO accounts (id, display_name, email, provider, config, credentials_ref, sync_state, color, is_active, created_at, updated_at)
         VALUES ('acc-2', 'Work Desk', 'boss@corp.test', 'imap', '{}', '', '{}', '#000', 1, '2026-01-01', '2026-01-01')",
    )
    .execute(&pool)
    .await
    .unwrap();
    for (id, subject, body, from, date, read) in [
        (
            "m-a",
            "Invoice March",
            "pay the invoice",
            "ann@example.com",
            "2026-03-01T00:00:00Z",
            true,
        ),
        (
            "m-b",
            "Holiday plans",
            "beach and sun",
            "bob@example.com",
            "2026-03-02T00:00:00Z",
            false,
        ),
        (
            "m-c",
            "Invoice April",
            "second invoice",
            "bob@example.com",
            "2026-03-03T00:00:00Z",
            false,
        ),
        (
            "m-d",
            "Team lunch",
            "pizza",
            "cy@example.com",
            "2026-03-04T00:00:00Z",
            true,
        ),
    ] {
        seed_message(
            &pool,
            SeedMessage {
                id,
                subject,
                body_text: body,
                from_address: from,
                date,
                is_read: read,
                ..Default::default()
            },
        )
        .await;
    }
    seed_attachment(&pool, "m-a", "Report_2026.PDF", 3_000_000).await;
    seed_attachment(&pool, "m-b", "photo.jpg", 100).await;
    sqlx::query("UPDATE messages SET has_attachments = 1 WHERE id IN ('m-a', 'm-b')")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE messages SET raw_size = CASE id WHEN 'm-a' THEN 3500000 WHEN 'm-b' THEN 20000 WHEN 'm-c' THEN 1000 ELSE NULL END")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE threads SET workflow_state = 'done' WHERE id = 'th-m-c'")
        .execute(&pool)
        .await
        .unwrap();
    // m-d lives in the other account.
    sqlx::query("INSERT INTO folders (id, account_id, name, full_path, folder_type, remote_id, message_count, unread_count, sync_enabled, sort_order, created_at, updated_at) VALUES ('fld-2', 'acc-2', 'Inbox', 'INBOX', 'inbox', 'INBOX', 0, 0, 1, 0, '2026-01-01', '2026-01-01')")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE messages SET account_id = 'acc-2', folder_id = 'fld-2' WHERE id = 'm-d'")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE threads SET account_id = 'acc-2' WHERE id = 'th-m-d'")
        .execute(&pool)
        .await
        .unwrap();
    pool
}

#[tokio::test]
async fn account_operator_matches_address_or_name() {
    let pool = seed_operator_fixture().await;
    assert_eq!(search_ids(&pool, "account:corp.test").await, ["m-d"]);
    assert_eq!(search_ids(&pool, "account:\"work desk\"").await, ["m-d"]);
    assert_eq!(
        search_ids(&pool, "account:me@example.com is:read").await,
        ["m-a"]
    );
    assert!(search_ids(&pool, "account:nobody").await.is_empty());
}

#[tokio::test]
async fn filename_operator_matches_names_and_wildcards() {
    let pool = seed_operator_fixture().await;
    assert_eq!(search_ids(&pool, "filename:*.pdf").await, ["m-a"]);
    assert_eq!(search_ids(&pool, "filename:report").await, ["m-a"]);
    assert_eq!(search_ids(&pool, "filename:photo.jp?").await, ["m-b"]);
    assert_eq!(
        search_ids(&pool, "filename:*.jpg invoice").await,
        Vec::<String>::new()
    );
    assert_eq!(search_ids(&pool, "filename:%").await, Vec::<String>::new());
}

#[tokio::test]
async fn size_operators_compare_the_stored_message_size() {
    let pool = seed_operator_fixture().await;
    assert_eq!(search_ids(&pool, "larger:1M").await, ["m-a"]);
    assert_eq!(search_ids(&pool, "larger:5k smaller:1m").await, ["m-b"]);
    assert_eq!(search_ids(&pool, "smaller:2k").await, ["m-c"]);
}

#[tokio::test]
async fn read_and_workflow_state_operators() {
    let pool = seed_operator_fixture().await;
    assert_eq!(search_ids(&pool, "is:read").await, ["m-a", "m-d"]);
    assert_eq!(search_ids(&pool, "is:done").await, ["m-c"]);
    assert!(search_ids(&pool, "is:snoozed").await.is_empty());
    assert!(search_ids(&pool, "is:read is:unread").await.is_empty());
}

#[tokio::test]
async fn age_operators_count_back_from_today() {
    let pool = seed_operator_fixture().await;
    sqlx::query("UPDATE messages SET date = strftime('%Y-%m-%dT%H:%M:%SZ', 'now', CASE id WHEN 'm-a' THEN '-10 days' ELSE '-500 days' END)")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(search_ids(&pool, "newer_than:2w").await, ["m-a"]);
    assert_eq!(
        search_ids(&pool, "older_than:1y").await,
        ["m-b", "m-c", "m-d"]
    );
    assert_eq!(
        search_ids(&pool, "newer_than:2y older_than:2w").await,
        ["m-b", "m-c", "m-d"]
    );
}

#[tokio::test]
async fn or_unions_alternatives_with_and_binding_tighter() {
    let pool = seed_operator_fixture().await;
    assert_eq!(search_ids(&pool, "holiday OR pizza").await, ["m-b", "m-d"]);
    // `invoice from:bob OR pizza` is (invoice AND from:bob) OR pizza.
    assert_eq!(
        search_ids(&pool, "invoice from:bob OR pizza").await,
        ["m-c", "m-d"]
    );
    assert_eq!(
        search_ids(&pool, "from:bob (holiday OR invoice)").await,
        ["m-b", "m-c"]
    );
    assert_eq!(
        search_ids(&pool, "(filename:*.pdf OR is:done) is:unread").await,
        ["m-c"]
    );
}

#[tokio::test]
async fn negation_works_inside_an_alternative() {
    let pool = seed_operator_fixture().await;
    assert_eq!(
        search_ids(&pool, "invoice -april OR beach").await,
        ["m-a", "m-b"]
    );
    assert_eq!(
        search_ids(&pool, "from:bob -(holiday OR april)").await,
        Vec::<String>::new()
    );
    assert_eq!(search_ids(&pool, "cy OR -invoice -holiday").await, ["m-d"]);
}

#[tokio::test]
async fn or_search_pages_and_scopes_to_an_account() {
    let pool = seed_operator_fixture().await;
    let repo = MessageSearchRepository::new(&pool);
    let mut input = query("invoice OR holiday OR pizza");
    input.limit = Some(2);
    let first = repo.search(&input).await.unwrap();
    assert_eq!(first.hits.len(), 2);
    assert!(first.has_more);
    input.cursor = first.next_cursor;
    let second = repo.search(&input).await.unwrap();
    assert_eq!(second.hits.len(), 2);
    assert!(!second.has_more);

    let mut scoped = query("invoice OR pizza");
    scoped.account_id = Some("acc-2".into());
    let hits = repo.search(&scoped).await.unwrap().hits;
    assert_eq!(
        hits.iter().map(|h| h.id.as_str()).collect::<Vec<_>>(),
        ["m-d"]
    );
}

#[tokio::test]
async fn malformed_boolean_input_degrades_to_text_search() {
    let pool = seed_operator_fixture().await;
    assert_eq!(search_ids(&pool, "pizza OR").await, ["m-d"]);
    assert_eq!(search_ids(&pool, "(pizza").await, ["m-d"]);
    assert_eq!(search_ids(&pool, "OR OR pizza)").await, ["m-d"]);
    assert!(search_ids(&pool, "( ) OR ()").await.is_empty());
    // FTS syntax typed by the user stays inert.
    assert!(search_ids(&pool, "\"pizza\" NEAR/2 x OR \"")
        .await
        .is_empty());
}

#[tokio::test]
async fn new_predicates_use_the_attachment_index() {
    let pool = seed_operator_fixture().await;
    let rows = sqlx::query(
        "EXPLAIN QUERY PLAN SELECT m.id FROM messages m
         WHERE EXISTS (SELECT 1 FROM attachments att WHERE att.message_id = m.id AND att.filename LIKE '%.pdf' ESCAPE '\\')",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    let detail: Vec<String> = rows
        .iter()
        .map(|row| sqlx::Row::get::<String, _>(row, 3))
        .collect();
    assert!(
        detail.iter().any(|d| d.contains("idx_attachments_message")),
        "{detail:?}"
    );
}

async fn search_ordered(pool: &SqlitePool, raw: &str) -> Vec<String> {
    MessageSearchRepository::new(pool)
        .search(&query(raw))
        .await
        .unwrap()
        .hits
        .into_iter()
        .map(|hit| hit.id)
        .collect()
}

async fn search_warnings(pool: &SqlitePool, raw: &str) -> Vec<(String, String)> {
    MessageSearchRepository::new(pool)
        .search(&query(raw))
        .await
        .unwrap()
        .warnings
        .into_iter()
        .map(|w| (w.operator, w.value))
        .collect()
}

#[tokio::test]
async fn account_operator_matches_the_label_the_user_sees() {
    let pool = pool().await;
    seed_account(&pool).await;
    // Label, sender name and address all differ.
    sqlx::query(
        "UPDATE accounts SET label = 'Studio Mail', display_name = 'Sender Person', email = 'quiet@host.test'",
    )
    .execute(&pool)
    .await
    .unwrap();
    seed_message(
        &pool,
        SeedMessage {
            id: "m-1",
            ..Default::default()
        },
    )
    .await;
    for hit in [
        "account:studio",
        "account:\"studio mail\"",
        "account:person",
        "account:quiet@host",
    ] {
        assert_eq!(search_ids(&pool, hit).await, ["m-1"], "{hit}");
    }
    assert!(search_ids(&pool, "account:other").await.is_empty());
    assert_eq!(search_ids(&pool, "-account:other").await, ["m-1"]);
    assert!(search_ids(&pool, "-account:studio").await.is_empty());
}

/// Messages as normal ingestion leaves them: no source size.
async fn seed_size_fixture() -> SqlitePool {
    let pool = pool().await;
    seed_account(&pool).await;
    for id in ["m-att", "m-prov", "m-raw", "m-none", "m-small", "m-done"] {
        seed_message(
            &pool,
            SeedMessage {
                id,
                ..Default::default()
            },
        )
        .await;
    }
    seed_attachment(&pool, "m-att", "big.bin", 10 << 20).await;
    seed_attachment(&pool, "m-small", "small.bin", 2 << 20).await;
    seed_attachment(&pool, "m-done", "other.bin", 10 << 20).await;
    sqlx::query("UPDATE messages SET provider_size = 8388608 WHERE id = 'm-prov'")
        .execute(&pool)
        .await
        .unwrap();
    // The stored source size wins over a provider estimate.
    sqlx::query("UPDATE messages SET raw_size = 100, provider_size = 9437184 WHERE id = 'm-raw'")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE threads SET workflow_state = 'done' WHERE id = 'th-m-done'")
        .execute(&pool)
        .await
        .unwrap();
    pool
}

#[tokio::test]
async fn size_filters_fall_back_to_the_provider_size_then_the_attachment_total() {
    let pool = seed_size_fixture().await;
    assert_eq!(
        search_ids(&pool, "larger:5M").await,
        ["m-att", "m-done", "m-prov"]
    );
    assert_eq!(search_ids(&pool, "smaller:1k").await, ["m-raw"]);
    // An unknown size matches neither bound, and its negation keeps it.
    for hit in search_ids(&pool, "larger:1b").await {
        assert_ne!(hit, "m-none");
    }
    for hit in search_ids(&pool, "smaller:1g").await {
        assert_ne!(hit, "m-none");
    }
    let not_large = search_ids(&pool, "-larger:5M").await;
    assert!(not_large.contains(&"m-none".to_string()));
    assert!(not_large.contains(&"m-raw".to_string()));
    assert!(!not_large.contains(&"m-att".to_string()));
}

#[tokio::test]
async fn repeated_operators_keep_every_condition() {
    let pool = seed_size_fixture().await;
    // The 1M alternative must not replace the 5M bound.
    assert_eq!(
        search_ids(&pool, "larger:5M (larger:1M OR is:done)").await,
        ["m-att", "m-done", "m-prov"]
    );
    assert_eq!(
        search_ids(&pool, "larger:5M larger:1M").await,
        ["m-att", "m-done", "m-prov"]
    );
    assert_eq!(search_ids(&pool, "larger:1M smaller:5M").await, ["m-small"]);
    // The strictest of two lower bounds decides, whichever comes first.
    assert_eq!(
        search_ids(&pool, "larger:1M larger:9M").await,
        ["m-att", "m-done"]
    );
    assert_eq!(
        search_ids(&pool, "larger:9M larger:1M").await,
        ["m-att", "m-done"]
    );

    seed_message(
        &pool,
        SeedMessage {
            id: "m-two",
            ..Default::default()
        },
    )
    .await;
    seed_message(
        &pool,
        SeedMessage {
            id: "m-one",
            ..Default::default()
        },
    )
    .await;
    seed_attachment(&pool, "m-two", "a.txt", 1).await;
    seed_attachment(&pool, "m-two", "b.pdf", 1).await;
    seed_attachment(&pool, "m-one", "a.txt", 1).await;
    assert_eq!(
        search_ids(&pool, "filename:a.txt filename:b.pdf").await,
        ["m-two"]
    );
    assert_eq!(
        search_ids(&pool, "filename:b.pdf filename:a.txt").await,
        ["m-two"]
    );
}

#[tokio::test]
async fn repeated_account_and_date_bounds_keep_every_condition() {
    let pool = seed_operator_fixture().await;
    assert_eq!(
        search_ids(&pool, "account:corp account:work").await,
        ["m-d"]
    );
    assert!(search_ids(&pool, "account:corp account:me@")
        .await
        .is_empty());
    assert_eq!(
        search_ids(&pool, "after:2026-03-03 after:2026-03-04").await,
        ["m-d"]
    );
    assert_eq!(
        search_ids(&pool, "after:2026-03-04 after:2026-03-03").await,
        ["m-d"]
    );
    assert_eq!(
        search_ids(&pool, "before:2026-03-03 before:2026-03-02").await,
        ["m-a"]
    );
}

#[tokio::test]
async fn a_dash_negates_the_operator_in_sql() {
    let pool = seed_operator_fixture().await;
    // m-a read, m-b unread, m-c unread and done, m-d read.
    assert_eq!(search_ids(&pool, "-(is:read OR is:done)").await, ["m-b"]);
    assert_eq!(search_ids(&pool, "-is:read -is:done").await, ["m-b"]);
    assert_eq!(search_ids(&pool, "-from:bob").await, ["m-a", "m-d"]);
    assert_eq!(search_ids(&pool, "-has:attachment").await, ["m-c", "m-d"]);
    assert_eq!(
        search_ids(&pool, "-account:corp").await,
        ["m-a", "m-b", "m-c"]
    );
    assert_eq!(search_ids(&pool, "-larger:1M").await, ["m-b", "m-c", "m-d"]);
    assert_eq!(
        search_ids(&pool, "-filename:*.pdf").await,
        ["m-b", "m-c", "m-d"]
    );
    assert_eq!(search_ids(&pool, "-subject:invoice").await, ["m-b", "m-d"]);
    // Flags, fields and plain words together; the words stay FTS exclusions.
    assert_eq!(
        search_ids(&pool, "invoice -is:done -pay").await,
        Vec::<String>::new()
    );
    assert_eq!(search_ids(&pool, "invoice -is:done").await, ["m-a"]);
    assert_eq!(
        search_ids(&pool, "from:cy OR -(is:read OR is:done)").await,
        ["m-b", "m-d"]
    );
    // The spelling of an operator is never searched.
    assert!(search_ids(&pool, "-(is:unread OR is:starred)")
        .await
        .contains(&"m-a".to_string()));
}

#[tokio::test]
async fn a_quoted_value_leaves_the_group_delimiter_alone() {
    let pool = seed_operator_fixture().await;
    assert_eq!(
        search_ids(&pool, r#"(from:ann OR subject:"Holiday plans") is:read"#).await,
        ["m-a"]
    );
    assert_eq!(
        search_ids(&pool, r#"(subject:"Holiday plans" OR from:cy) is:unread"#).await,
        ["m-b"]
    );
}

#[tokio::test]
async fn an_unclosed_group_searches_its_words_as_plain_text() {
    let pool = seed_operator_fixture().await;
    // Not "pizza OR lunch": both words, no disjunction.
    assert_eq!(search_ids(&pool, "(pizza lunch").await, ["m-d"]);
    assert!(search_ids(&pool, "(pizza OR holiday").await.is_empty());
    assert_eq!(
        search_warnings(&pool, "(pizza OR holiday").await,
        [("or".to_string(), "unbalanced".to_string())]
    );
}

#[tokio::test]
async fn hostile_nesting_and_width_are_bounded() {
    let pool = seed_operator_fixture().await;
    let depth = 100_000;
    let nested = format!("{}pizza{}", "(".repeat(depth), ")".repeat(depth));
    assert_eq!(search_ids(&pool, &nested).await, ["m-d"]);
    let spaced = format!("{} pizza {}", "( ".repeat(depth), ") ".repeat(depth));
    assert_eq!(search_ids(&pool, &spaced).await, ["m-d"]);
    assert_eq!(
        search_warnings(&pool, &nested).await,
        [("or".to_string(), "too_complex".to_string())]
    );
    let wide = (0..5_000)
        .map(|i| format!("w{i}"))
        .collect::<Vec<_>>()
        .join(" OR ");
    let response = MessageSearchRepository::new(&pool)
        .search(&query(&wide))
        .await
        .unwrap();
    assert!(response.hits.is_empty());
    assert!(response.warnings.iter().any(|w| w.value == "too_complex"));
}

#[tokio::test]
async fn an_age_beyond_the_calendar_warns_instead_of_panicking() {
    let pool = seed_operator_fixture().await;
    for raw in [
        "999999999999d",
        "9223372036854775807y",
        "99999999999999999999w",
    ] {
        let q = format!("pizza older_than:{raw} newer_than:{raw}");
        assert_eq!(search_ids(&pool, &q).await, ["m-d"], "{raw}");
        let warned = search_warnings(&pool, &q).await;
        assert_eq!(warned.len(), 2, "{raw}");
    }
}

#[tokio::test]
async fn text_only_alternatives_keep_relevance_ranking() {
    let pool = pool().await;
    seed_account(&pool).await;
    // The ranked path orders by weighted bm25; an OR of text-only alternatives must
    // not fall back to plain date order, so it has to equal the single-term result.
    seed_message(
        &pool,
        SeedMessage {
            id: "m-subject",
            subject: "Budget",
            body_text: "figures",
            date: "2026-03-02T00:00:00Z",
            ..Default::default()
        },
    )
    .await;
    seed_message(
        &pool,
        SeedMessage {
            id: "m-body",
            subject: "Notes",
            body_text: "budget budget",
            date: "2026-03-01T00:00:00Z",
            ..Default::default()
        },
    )
    .await;
    let single = search_ordered(&pool, "budget").await;
    assert_eq!(single.len(), 2);
    assert_eq!(search_ordered(&pool, "budget OR budget").await, single);
    assert_eq!(search_ordered(&pool, "budget OR zzzz").await, single);
    assert_eq!(search_ordered(&pool, "(budget OR zzzz)").await, single);
    // Highlights survive: the ranked path marks the matches.
    let hit = &MessageSearchRepository::new(&pool)
        .search(&query("budget OR zzzz"))
        .await
        .unwrap()
        .hits[0];
    assert!(hit.snippet.contains('\u{1}'), "{:?}", hit.snippet);
}

#[tokio::test]
async fn alternatives_with_operators_page_without_overlap_across_tied_dates() {
    let pool = pool().await;
    seed_account(&pool).await;
    // Seven threads on the same instant: only the thread id orders them.
    for id in ["m-1", "m-2", "m-3", "m-4", "m-5", "m-6", "m-7"] {
        seed_message(
            &pool,
            SeedMessage {
                id,
                date: "2026-03-01T00:00:00Z",
                subject: "tie",
                ..Default::default()
            },
        )
        .await;
    }
    let repo = MessageSearchRepository::new(&pool);
    let raw = "is:read subject:tie OR from:nobody@example.com";
    let mut full_input = query(raw);
    full_input.limit = Some(500);
    let full: Vec<String> = repo
        .search(&full_input)
        .await
        .unwrap()
        .hits
        .into_iter()
        .map(|h| h.thread_id)
        .collect();
    assert_eq!(full.len(), 7);
    let mut sorted = full.clone();
    sorted.sort_by(|a, b| b.cmp(a));
    assert_eq!(full, sorted, "ties break by thread id, newest id first");

    let mut paged = Vec::new();
    let mut input = query(raw);
    input.limit = Some(3);
    loop {
        let page = repo.search(&input).await.unwrap();
        paged.extend(page.hits.iter().map(|h| h.thread_id.clone()));
        if !page.has_more {
            break;
        }
        input.cursor = page.next_cursor;
    }
    assert_eq!(paged, full);
}

#[tokio::test]
async fn wildcards_in_subject_from_and_cc_values_are_literal() {
    let pool = pool().await;
    seed_account(&pool).await;
    for (id, subject, from, cc) in [
        ("m-pct", "100% sure", "a_b@x.test", r#"["a_b@x.test"]"#),
        ("m-num", "1000 things", "axb@x.test", r#"["axb@x.test"]"#),
    ] {
        seed_message(
            &pool,
            SeedMessage {
                id,
                subject,
                from_address: from,
                from_name: "N",
                cc_addresses: Some(cc),
                ..Default::default()
            },
        )
        .await;
    }
    assert_eq!(search_ids(&pool, "subject:100%").await, ["m-pct"]);
    assert_eq!(search_ids(&pool, "from:a_b").await, ["m-pct"]);
    // The cc index is not built yet here, so this is the LIKE fallback.
    assert!(is_pending(&pool, &CC_INDEX).await.unwrap());
    assert_eq!(search_ids(&pool, "cc:a_b").await, ["m-pct"]);
    assert!(search_ids(&pool, "subject:%")
        .await
        .iter()
        .all(|id| id == "m-pct"));
}

#[tokio::test]
async fn list_operator_reads_the_stored_list_id() {
    let pool = pool().await;
    seed_account(&pool).await;
    for id in ["m-dev", "m-news", "m-none"] {
        seed_message(
            &pool,
            SeedMessage {
                id,
                ..Default::default()
            },
        )
        .await;
    }
    sqlx::query("UPDATE messages SET list_id = CASE id WHEN 'm-dev' THEN 'dev.lists.example.org' WHEN 'm-news' THEN 'news.example.com' END")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(search_ids(&pool, "list:dev").await, ["m-dev"]);
    assert_eq!(search_ids(&pool, "list:example").await, ["m-dev", "m-news"]);
    assert_eq!(
        search_ids(&pool, "list:dev OR list:news").await,
        ["m-dev", "m-news"]
    );
    assert_eq!(search_ids(&pool, "-list:dev").await, ["m-news", "m-none"]);
    assert!(search_ids(&pool, "list:%").await.is_empty());
}

#[tokio::test]
async fn the_list_id_repair_fills_rows_with_stored_headers() {
    use satchel_core::db::data_repairs::LIST_ID;
    let pool = pool().await;
    seed_account(&pool).await;
    for id in ["m-hdr", "m-plain"] {
        seed_message(
            &pool,
            SeedMessage {
                id,
                ..Default::default()
            },
        )
        .await;
    }
    sqlx::query(
        "UPDATE messages SET raw_headers = 'Subject: x\r\nList-Id: Dev list\r\n <Dev.Lists.Example.org>\r\n\r\n' WHERE id = 'm-hdr'",
    )
    .execute(&pool)
    .await
    .unwrap();
    assert!(is_pending(&pool, &LIST_ID).await.unwrap());
    run_repair(&pool, &LIST_ID, 1, None, |_| {}).await.unwrap();
    assert!(!is_pending(&pool, &LIST_ID).await.unwrap());
    assert_eq!(search_ids(&pool, "list:dev.lists").await, ["m-hdr"]);
    let stored: Option<String> =
        sqlx::query_scalar("SELECT list_id FROM messages WHERE id = 'm-plain'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(stored, None);
}

#[tokio::test]
async fn the_list_id_repair_reads_stored_sources_for_ids_and_sizes() {
    use satchel_core::db::data_repairs::LIST_ID;
    let pool = pool().await;
    seed_account(&pool).await;
    for id in ["m-body", "m-source", "m-synced"] {
        seed_message(
            &pool,
            SeedMessage {
                id,
                ..Default::default()
            },
        )
        .await;
    }
    let source = format!(
        "List-Id: <dev.lists.example.org>\r\nSubject: x\r\n\r\n{}",
        "x".repeat(200_000)
    )
    .into_bytes();
    // Only the header section counts, not a header quoted in the body.
    let quoted = b"Subject: x\r\n\r\nList-Id: <quoted.example.org>\r\n".to_vec();
    for (id, bytes) in [("m-source", &source), ("m-body", &quoted)] {
        sqlx::query("UPDATE messages SET original_source = ? WHERE id = ?")
            .bind(bytes)
            .bind(id)
            .execute(&pool)
            .await
            .unwrap();
    }
    run_repair(&pool, &LIST_ID, 1, None, |_| {}).await.unwrap();
    let rows: Vec<(String, Option<String>, Option<i64>)> =
        sqlx::query_as("SELECT id, list_id, provider_size FROM messages ORDER BY id")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(
        rows,
        [
            ("m-body".into(), None, Some(quoted.len() as i64)),
            (
                "m-source".into(),
                Some("dev.lists.example.org".into()),
                Some(source.len() as i64)
            ),
            ("m-synced".into(), None, None),
        ]
    );
    assert_eq!(search_ids(&pool, "larger:100k").await, ["m-source"]);
}

#[tokio::test]
async fn the_list_id_repair_never_stores_a_cut_header_field() {
    use satchel_core::db::data_repairs::LIST_ID;
    let pool = pool().await;
    seed_account(&pool).await;
    // `pad` bytes of header before `rest`.
    let source = |pad: usize, rest: &str| {
        let filler = "a".repeat(pad - "X-Pad: \r\n".len());
        format!("X-Pad: {filler}\r\n{rest}").into_bytes()
    };
    let field = "List-Id: <dev.lists.example.org>\r\n\r\nbody";
    let cases = [
        // The first read ends after `<dev.lis`.
        (
            "m-cross",
            source(64 * 1024 - "List-Id: <dev.lis".len(), field),
        ),
        // The field is folded across the end of the first read.
        (
            "m-folded",
            source(
                64 * 1024 - "List-Id: Dev\r\n".len(),
                "List-Id: Dev\r\n <dev.lists.example.org>\r\n\r\nbody",
            ),
        ),
        ("m-later", source(200_000, field)),
        // A header block beyond the bound is skipped, here cut inside the field.
        (
            "m-huge",
            source(1024 * 1024 - "List-Id: <dev.lis".len(), field),
        ),
    ];
    for (id, bytes) in &cases {
        seed_message(
            &pool,
            SeedMessage {
                id,
                ..Default::default()
            },
        )
        .await;
        sqlx::query("UPDATE messages SET original_source = ? WHERE id = ?")
            .bind(bytes)
            .bind(id)
            .execute(&pool)
            .await
            .unwrap();
    }
    run_repair(&pool, &LIST_ID, 10, None, |_| {}).await.unwrap();
    let rows: Vec<(String, Option<String>)> =
        sqlx::query_as("SELECT id, list_id FROM messages ORDER BY id")
            .fetch_all(&pool)
            .await
            .unwrap();
    let dev = Some("dev.lists.example.org".to_string());
    assert_eq!(
        rows,
        [
            ("m-cross".into(), dev.clone()),
            ("m-folded".into(), dev.clone()),
            ("m-huge".into(), None),
            ("m-later".into(), dev),
        ]
    );
}

#[tokio::test]
async fn migration_0285_restarts_a_half_run_list_id_repair() {
    let pool = pool().await;
    let cursor = || async {
        sqlx::query_scalar::<_, String>(
            "SELECT value FROM app_settings WHERE key = 'data_repair.list_id'",
        )
        .fetch_optional(&pool)
        .await
        .unwrap()
    };
    let migration = include_str!("../src/db/migrations/0285_list_id_repair_reads_sources.sql");
    for before in [
        "UPDATE app_settings SET value = '4000' WHERE key = 'data_repair.list_id'",
        "DELETE FROM app_settings WHERE key = 'data_repair.list_id'",
    ] {
        sqlx::query(before).execute(&pool).await.unwrap();
        sqlx::raw_sql(migration).execute(&pool).await.unwrap();
        assert_eq!(cursor().await.as_deref(), Some(""), "{before}");
    }
}

#[tokio::test]
async fn a_sixteen_way_mixed_query_plans_without_scanning_attachments() {
    let pool = pool().await;
    seed_account(&pool).await;
    sqlx::raw_sql(
        "WITH RECURSIVE n(x) AS (VALUES(0) UNION ALL SELECT x + 1 FROM n WHERE x < 4999)
         INSERT INTO threads (id, account_id, subject, last_message_date, message_count, unread_count, has_attachments, participants, snippet, workflow_state, workflow_changed_at, created_at, updated_at)
         SELECT printf('t%05d', x), 'acc-1', 'subject ' || x, printf('2026-%02d-%02dT10:00:00Z', 1 + x % 12, 1 + x % 28), 1, x % 2, x % 5 = 0, '[]', '', 'inbox', '2026-01-01', '2026-01-01', '2026-01-01' FROM n;
         WITH RECURSIVE n(x) AS (VALUES(0) UNION ALL SELECT x + 1 FROM n WHERE x < 4999)
         INSERT INTO messages (id, account_id, folder_id, thread_id, from_address, from_name, to_addresses, cc_addresses, subject, date, body_text, snippet, is_read, is_starred, is_draft, is_sent, has_attachments, provider_size, list_id, created_at, updated_at)
         SELECT printf('m%05d', x), 'acc-1', 'fld-inbox', printf('t%05d', x), 'sender' || (x % 300) || '@x.test', 'Sender ' || (x % 300), '[\"me@example.com\"]', '[]',
                CASE WHEN x % 7 = 0 THEN 'Invoice ' || x ELSE 'Weekly notes ' || x END, printf('2026-%02d-%02dT10:00:00Z', 1 + x % 12, 1 + x % 28),
                CASE WHEN x % 4 = 0 THEN 'budget plan figures' ELSE 'plan figures' END, 'snippet', x % 2, x % 11 = 0, 0, 0, x % 5 = 0, x * 1000, CASE WHEN x % 13 = 0 THEN 'news.example.com' END, '2026-01-01', '2026-01-01' FROM n;
         INSERT INTO attachments (id, message_id, filename, content_type, size, created_at)
         SELECT 'a' || id, id, CASE WHEN rowid % 2 = 0 THEN 'report.pdf' ELSE 'photo.jpg' END, 'application/octet-stream', 5000, '2026-01-01' FROM messages WHERE has_attachments = 1;",
    )
    .execute(&pool)
    .await
    .unwrap();
    let raw = "from:sender7@x.test OR subject:invoice OR filename:*.pdf OR larger:1M OR list:news \
               OR is:unread OR account:me OR cc:ann OR to:bob OR in:sent OR has:attachment \
               OR after:30d OR is:starred OR budget OR \"weekly notes\" OR -is:read plan";
    let repo = MessageSearchRepository::new(&pool);
    let started = std::time::Instant::now();
    let response = repo.search(&query(raw)).await.unwrap();
    let elapsed = started.elapsed();
    assert!(!response.hits.is_empty());
    let plan = repo.explain(&query(raw)).await.unwrap();
    eprintln!(
        "16 alternatives over 5000 messages: {elapsed:?}\n{}",
        plan.join("\n")
    );
    assert!(
        plan.iter().any(|d| d.contains("idx_attachments_message")),
        "attachment lookups must use the message index:\n{plan:#?}"
    );
    assert!(
        !plan.iter().any(|d| d.contains("SCAN att")),
        "attachments must not be scanned:\n{plan:#?}"
    );
}

fn remote_plan(
    raw: &str,
    dialect: RemoteDialect,
    email: &str,
    name: &str,
    label: Option<&str>,
    workflow_labels: bool,
) -> RemoteSearch {
    plan_remote_search(
        raw,
        dialect,
        &RemoteAccount {
            email,
            display_name: name,
            label,
            workflow_labels,
        },
    )
}

/// The text of a plan that needs no label condition.
fn remote(
    raw: &str,
    dialect: RemoteDialect,
    email: &str,
    name: &str,
    label: Option<&str>,
    workflow_labels: bool,
) -> Option<String> {
    let mut requests = remote_plan(raw, dialect, email, name, label, workflow_labels).requests;
    assert!(requests.len() <= 1, "{requests:?}");
    requests.pop().map(|request| {
        assert!(request.labels.is_empty() && request.excluded_labels.is_empty());
        request.query
    })
}

#[test]
fn account_is_decided_per_account_before_any_request() {
    use RemoteDialect::{Gmail, Graph};
    let work = |q| remote(q, Gmail, "me@corp.test", "Mara", Some("Studio"), false);
    let other = |q| remote(q, Gmail, "x@home.test", "Home", None, false);
    assert_eq!(work("invoice account:studio").as_deref(), Some("invoice"));
    assert_eq!(other("invoice account:studio"), None);
    assert_eq!(work("invoice account:home"), None);
    assert_eq!(other("invoice -account:studio").as_deref(), Some("invoice"));
    assert_eq!(work("invoice -account:studio"), None);
    // The other alternative still reaches the account that does not match the first.
    assert_eq!(
        other("(account:studio invoice) OR (account:home receipt)").as_deref(),
        Some("receipt")
    );
    assert_eq!(
        remote(
            "invoice account:studio",
            Graph,
            "me@corp.test",
            "Mara",
            Some("Studio"),
            false
        )
        .as_deref(),
        Some("invoice")
    );
}

#[test]
fn unverifiable_alternatives_are_dropped_not_widened() {
    use RemoteDialect::{Gmail, Graph};
    // Graph cannot check read state, so that branch must not be sent loosely.
    assert_eq!(
        remote("is:read OR invoice", Graph, "a@b.test", "A", None, false).as_deref(),
        Some("invoice")
    );
    assert_eq!(remote("is:read", Graph, "a@b.test", "A", None, false), None);
    // Exclusions alone would ask for everything.
    assert_eq!(
        remote("-invoice", Gmail, "a@b.test", "A", None, false),
        None
    );
    assert_eq!(
        remote("a OR b -c", Gmail, "a@b.test", "A", None, false).as_deref(),
        Some("(a) OR (b -c)")
    );
}

#[test]
fn gmail_workflow_state_selects_satchel_labels_only_when_authoritative() {
    use RemoteDialect::Gmail;
    let plan = |q, labels| remote_plan(q, Gmail, "a@b.test", "A", None, labels);
    // The label name is never spelled in `q`.
    assert_eq!(
        plan("is:done invoice", true).requests,
        [RemoteRequest {
            query: "invoice".into(),
            labels: vec!["Satchel/Done"],
            excluded_labels: vec![],
        }]
    );
    assert_eq!(
        plan("-in:snoozed", true).requests,
        [RemoteRequest {
            query: String::new(),
            labels: vec![],
            excluded_labels: vec!["Satchel/Snoozed"],
        }]
    );
    // A label cannot be one side of a textual `OR`: it gets its own request.
    assert_eq!(
        plan("(is:done invoice) OR receipt OR offer", true).requests,
        [
            RemoteRequest {
                query: "(receipt) OR (offer)".into(),
                ..Default::default()
            },
            RemoteRequest {
                query: "invoice".into(),
                labels: vec!["Satchel/Done"],
                excluded_labels: vec![],
            },
        ]
    );
    for q in ["is:done invoice", "is:snoozed"] {
        let local_only = plan(q, false);
        assert!(local_only.requests.is_empty(), "{q}");
        assert_eq!(local_only.unsupported.len(), 1, "{q}");
    }
}

#[test]
fn conditions_a_provider_cannot_check_are_named() {
    use RemoteDialect::{Gmail, Graph};
    let graph = |q| remote_plan(q, Graph, "a@b.test", "A", None, false);
    let plan = graph("is:read list:dev in:inbox invoice");
    assert!(plan.requests.is_empty());
    assert_eq!(plan.unsupported, ["is:read", "list:", "in:inbox"]);
    // The rest of an `OR` is still asked, and the dropped part is still named.
    let plan = graph("(is:unread invoice) OR (is:starred) OR receipt");
    assert_eq!(plan.requests.len(), 1);
    assert_eq!(plan.requests[0].query, "receipt");
    assert_eq!(plan.unsupported, ["is:unread", "is:starred"]);
    assert_eq!(
        graph("after:2026-03-01T10:00:00Z x").unsupported,
        ["after:"]
    );
    // Another account's alternative says nothing about this one.
    assert!(graph("is:read account:elsewhere").unsupported.is_empty());
    assert_eq!(
        remote_plan("in:todo x", Gmail, "a@b.test", "A", None, true).unsupported,
        ["in:todo"]
    );
    assert!(graph("from:bob invoice").unsupported.is_empty());
}

#[test]
fn provider_queries_keep_repeated_conditions_and_negation() {
    use RemoteDialect::{Gmail, Graph};
    let gmail = remote(
        "larger:1M larger:5M -from:bob invoice",
        Gmail,
        "a@b.test",
        "A",
        None,
        false,
    )
    .unwrap();
    assert!(
        gmail.contains("larger:1048576") && gmail.contains("larger:5242880"),
        "{gmail}"
    );
    assert!(gmail.contains("-from:"), "{gmail}");
    let graph = remote("-from:bob invoice", Graph, "a@b.test", "A", None, false).unwrap();
    assert!(graph.contains("NOT from:"), "{graph}");
}

#[test]
fn an_expression_that_lost_a_condition_sends_no_request() {
    use RemoteDialect::{Gmail, Graph};
    let q = "budget -(account:work OR (is:read from:ann))";
    for dialect in [Gmail, Graph] {
        assert_eq!(remote(q, dialect, "me@work.test", "Mara", None, true), None);
        assert_eq!(remote(q, dialect, "me@home.test", "Mara", None, true), None);
    }
    // Any other fallback or ignored operator does the same.
    assert_eq!(remote("(a OR b", Gmail, "a@b.test", "A", None, false), None);
    assert_eq!(
        remote("a larger:big", Gmail, "a@b.test", "A", None, false),
        None
    );
}

#[test]
fn provider_date_bounds_keep_the_time_of_day() {
    use RemoteDialect::{Gmail, Graph};
    let q = "plan after:2026-03-01T10:00:00Z before:2026-03-01T12:00:00Z";
    let after = chrono::DateTime::parse_from_rfc3339("2026-03-01T10:00:00Z")
        .unwrap()
        .timestamp();
    let gmail = remote(q, Gmail, "a@b.test", "A", None, false).unwrap();
    assert!(gmail.contains(&format!("after:{after}")), "{gmail}");
    assert!(
        gmail.contains(&format!("before:{}", after + 7200)),
        "{gmail}"
    );
    // Graph states whole days only: a bound with a time cannot be stated.
    assert_eq!(remote(q, Graph, "a@b.test", "A", None, false), None);
    assert_eq!(
        remote("plan after:2026-03-01", Graph, "a@b.test", "A", None, false).as_deref(),
        Some("received>=2026-03-01 plan")
    );
}

#[tokio::test]
async fn account_labels_fold_case_with_unicode_rules() {
    let pool = pool().await;
    seed_account(&pool).await;
    sqlx::query("UPDATE accounts SET label = 'BÜRO' WHERE id = 'acc-1'")
        .execute(&pool)
        .await
        .unwrap();
    seed_message(
        &pool,
        SeedMessage {
            id: "m-1",
            ..Default::default()
        },
    )
    .await;
    for q in ["account:büro", "account:BÜRO", "account:bü"] {
        assert_eq!(search_ids(&pool, q).await, ["m-1"], "{q}");
    }
    assert!(search_ids(&pool, "account:buro").await.is_empty());
    assert!(search_ids(&pool, "-account:büro").await.is_empty());
}

#[test]
fn the_remote_account_matches_an_uppercase_umlaut_label() {
    let q = remote(
        "a account:büro",
        RemoteDialect::Gmail,
        "x@y.test",
        "X",
        Some("BÜRO"),
        false,
    );
    assert_eq!(q.as_deref(), Some("a"));
}
