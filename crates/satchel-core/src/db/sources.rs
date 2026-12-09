//! Persistence of feed and webhook sources. A source is an `accounts` row with
//! a kind other than `email`; its articles are ordinary threads and messages.
//! Config columns hold ciphertext; sealing and opening it stays with the caller.

use sqlx::{Executor, FromRow, Sqlite, SqliteConnection};

pub const SOURCE_SELECT: &str =
    "SELECT a.id, a.display_name, a.email AS identity, a.kind, a.provider,
    a.color, a.config, a.feed_local_origin, a.last_sync_at, a.last_sync_error, a.last_sync_error_at,
    (SELECT COUNT(*) FROM threads t WHERE t.account_id = a.id
       AND t.workflow_state IN ('inbox', 'todo') AND t.unread_count > 0) AS unread_count,
    (SELECT COUNT(*) FROM threads t WHERE t.account_id = a.id) AS item_count
    FROM accounts a";

#[derive(FromRow)]
pub struct SourceRow {
    pub id: String,
    pub display_name: String,
    pub identity: String,
    pub kind: String,
    pub provider: String,
    pub color: Option<String>,
    pub config: String,
    pub feed_local_origin: Option<String>,
    pub last_sync_at: Option<String>,
    pub last_sync_error: Option<String>,
    pub last_sync_error_at: Option<String>,
    pub unread_count: i64,
    pub item_count: i64,
}

/// What a poll acts on, from one read: an import may replace the address and
/// the permission at any time, and one must never be paired with a stale other.
#[derive(FromRow)]
pub struct FeedRow {
    pub email: String,
    pub sync_state: Option<String>,
    pub local_origin: Option<String>,
}

pub struct NewSource<'a> {
    pub id: &'a str,
    pub name: &'a str,
    pub identity: &'a str,
    pub kind: &'a str,
    /// Already sealed.
    pub config: &'a str,
    pub credentials_ref: &'a str,
    pub color: &'a str,
    pub local_origin: Option<&'a str>,
    pub now: &'a str,
}

pub struct NewFeedFolder<'a> {
    pub id: &'a str,
    pub account_id: &'a str,
    pub name: &'a str,
    pub folder_type: &'a str,
    pub now: &'a str,
}

pub struct NewArticleThread<'a> {
    pub id: &'a str,
    pub account_id: &'a str,
    pub subject: &'a str,
    pub date: &'a str,
    pub participants: &'a str,
    pub snippet: &'a str,
    pub priority: i64,
}

pub struct NewArticleMessage<'a> {
    pub id: &'a str,
    pub account_id: &'a str,
    pub folder_id: &'a str,
    pub thread_id: &'a str,
    pub message_id_header: &'a str,
    pub from_address: &'a str,
    pub from_name: &'a str,
    pub subject: &'a str,
    pub date: &'a str,
    pub body_text: &'a str,
    pub body_html: Option<&'a str>,
    pub original_body_html: Option<&'a str>,
    pub snippet: &'a str,
    pub remote_id: &'a str,
    pub source_payload: &'a str,
}

/// Active sources, oldest first.
pub async fn list_active<'e, E>(executor: E) -> Result<Vec<SourceRow>, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query_as::<_, SourceRow>(&format!(
        "{SOURCE_SELECT} WHERE a.kind <> 'email' AND a.is_active=1 ORDER BY a.created_at"
    ))
    .fetch_all(executor)
    .await
}

pub async fn find_active<'e, E>(executor: E, id: &str) -> Result<Option<SourceRow>, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query_as::<_, SourceRow>(&format!(
        "{SOURCE_SELECT} WHERE a.id = ? AND a.kind <> 'email' AND a.is_active=1"
    ))
    .bind(id)
    .fetch_optional(executor)
    .await
}

pub async fn insert_source(
    conn: &mut SqliteConnection,
    source: &NewSource<'_>,
) -> Result<(), sqlx::Error> {
    sqlx::query("INSERT INTO accounts (id,display_name,email,provider,kind,config,credentials_ref,sync_state,color,is_active,created_at,updated_at,feed_local_origin) VALUES (?,?,?,?,?,?,?,'{}',?,1,?,?,?)")
        .bind(source.id).bind(source.name).bind(source.identity).bind(source.kind).bind(source.kind).bind(source.config)
        .bind(source.credentials_ref).bind(source.color).bind(source.now).bind(source.now).bind(source.local_origin)
        .execute(conn).await?;
    Ok(())
}

pub async fn insert_feed_folder(
    conn: &mut SqliteConnection,
    folder: &NewFeedFolder<'_>,
) -> Result<(), sqlx::Error> {
    sqlx::query("INSERT INTO folders (id,account_id,name,full_path,folder_type,remote_id,message_count,unread_count,sync_enabled,sort_order,created_at,updated_at) VALUES (?,?,?,?,?,?,0,0,1,0,?,?)")
        .bind(folder.id).bind(folder.account_id).bind(folder.name).bind(folder.name).bind(folder.folder_type).bind(folder.account_id).bind(folder.now).bind(folder.now)
        .execute(conn).await?;
    Ok(())
}

/// Retire a source; its articles stay.
pub async fn deactivate<'e, E>(executor: E, id: &str, now: &str) -> Result<(), sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query("UPDATE accounts SET is_active=0,updated_at=? WHERE id=? AND kind<>'email'")
        .bind(now)
        .bind(id)
        .execute(executor)
        .await?;
    Ok(())
}

/// Whether an active feed already has this address (case-insensitive).
pub async fn active_feed_exists<'e, E>(executor: E, url: &str) -> Result<bool, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    Ok(sqlx::query_scalar::<_, i64>(
        "SELECT 1 FROM accounts WHERE kind='rss' AND is_active=1 AND LOWER(email)=LOWER(?)",
    )
    .bind(url)
    .fetch_optional(executor)
    .await?
    .is_some())
}

/// `(kind, sealed config, identity)` of an active source; an error when none.
pub async fn for_update(
    conn: &mut SqliteConnection,
    id: &str,
) -> Result<(String, String, String), sqlx::Error> {
    sqlx::query_as(
        "SELECT kind, config, email FROM accounts WHERE id = ? AND kind <> 'email' AND is_active = 1",
    )
    .bind(id)
    .fetch_one(conn)
    .await
}

/// Store the merged config; name and colour keep their value when `None`.
pub async fn update_settings(
    conn: &mut SqliteConnection,
    id: &str,
    config: &str,
    name: Option<&str>,
    color: Option<&str>,
    now: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE accounts SET config = ?, display_name = COALESCE(?, display_name), color = COALESCE(?, color), updated_at = ? WHERE id = ?")
        .bind(config)
        .bind(name)
        .bind(color)
        .bind(now)
        .bind(id)
        .execute(conn)
        .await?;
    Ok(())
}

pub async fn set_feed_local_origin(
    conn: &mut SqliteConnection,
    id: &str,
    origin: Option<&str>,
) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE accounts SET feed_local_origin = ? WHERE id = ?")
        .bind(origin)
        .bind(id)
        .execute(conn)
        .await?;
    Ok(())
}

/// Retype the feed's own folder (Inbox or not) and drop the first-paint cache
/// that would keep showing the old Inbox.
pub async fn retype_feed_folder(
    conn: &mut SqliteConnection,
    folder_id: &str,
    folder_type: &str,
    name: &str,
    now: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE folders SET folder_type = ?, name = ?, full_path = ?, updated_at = ? WHERE id = ?",
    )
    .bind(folder_type)
    .bind(name)
    .bind(name)
    .bind(now)
    .bind(folder_id)
    .execute(&mut *conn)
    .await?;
    crate::db::threads::clear_thread_list_snapshots(conn).await
}

/// The kind, name and sealed config of an active source.
pub async fn notify_info<'e, E>(
    executor: E,
    id: &str,
) -> Result<Option<(String, String, String)>, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query_as::<_, (String, String, String)>(
        "SELECT kind,display_name,config FROM accounts WHERE id=? AND is_active=1",
    )
    .bind(id)
    .fetch_optional(executor)
    .await
}

/// `(kind, name)` of an active source; `RowNotFound` when there is none.
pub async fn kind_and_name<'e, E>(executor: E, id: &str) -> Result<(String, String), sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query_as(
        "SELECT kind,display_name FROM accounts WHERE id=? AND kind<>'email' AND is_active=1",
    )
    .bind(id)
    .fetch_one(executor)
    .await
}

/// `(message id, thread id)` of the article with this external id.
pub async fn article_by_external_id<'e, E>(
    executor: E,
    account_id: &str,
    external_id: &str,
) -> Result<Option<(String, String)>, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query_as::<_, (String, String)>(
        "SELECT id,thread_id FROM messages WHERE account_id=? AND remote_id=? LIMIT 1",
    )
    .bind(account_id)
    .bind(external_id)
    .fetch_optional(executor)
    .await
}

/// Create the article's thread, or count one more message in it.
pub async fn upsert_article_thread(
    conn: &mut SqliteConnection,
    thread: &NewArticleThread<'_>,
    now: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("INSERT INTO threads (id,account_id,subject,last_message_date,message_count,unread_count,has_attachments,participants,snippet,workflow_state,workflow_changed_at,priority,board_column,category,created_at,updated_at) VALUES (?,?,?,?,1,1,0,?,?,'inbox',?,?,'inbox','updates',?,?) ON CONFLICT(id) DO UPDATE SET subject=excluded.subject,last_message_date=excluded.last_message_date,message_count=threads.message_count+1,unread_count=threads.unread_count+1,snippet=excluded.snippet,priority=MAX(threads.priority,excluded.priority),updated_at=excluded.updated_at")
        .bind(thread.id).bind(thread.account_id).bind(thread.subject).bind(thread.date).bind(thread.participants).bind(thread.snippet).bind(now).bind(thread.priority).bind(now).bind(now)
        .execute(conn).await?;
    Ok(())
}

pub async fn insert_article_message(
    conn: &mut SqliteConnection,
    message: &NewArticleMessage<'_>,
    now: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("INSERT INTO messages (id,account_id,folder_id,thread_id,message_id_header,from_address,from_name,to_addresses,cc_addresses,subject,date,body_text,body_html,original_body_html,snippet,is_read,is_sent,has_attachments,remote_id,source_payload,created_at,updated_at) VALUES (?,?,?,?,?,?,?,'[]','[]',?,?,?,?,?,?,0,0,0,?,?,?,?)")
        .bind(message.id).bind(message.account_id).bind(message.folder_id).bind(message.thread_id).bind(message.message_id_header).bind(message.from_address).bind(message.from_name).bind(message.subject).bind(message.date).bind(message.body_text).bind(message.body_html).bind(message.original_body_html).bind(message.snippet).bind(message.remote_id).bind(message.source_payload).bind(now).bind(now)
        .execute(conn).await?;
    Ok(())
}

pub async fn record_poll_error<'e, E>(
    executor: E,
    id: &str,
    error: &str,
    at: &str,
) -> Result<(), sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query("UPDATE accounts SET sync_status='error',last_sync_error=?,last_sync_error_at=?,updated_at=? WHERE id=?")
        .bind(error)
        .bind(at)
        .bind(at)
        .bind(id)
        .execute(executor)
        .await?;
    Ok(())
}

/// `(id, sealed config, last sync, last error)` of every active feed.
pub async fn active_feeds<'e, E>(
    executor: E,
) -> Result<Vec<(String, String, Option<String>, Option<String>)>, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query_as::<_, (String, String, Option<String>, Option<String>)>(
        "SELECT id,config,last_sync_at,last_sync_error_at FROM accounts WHERE kind='rss' AND is_active=1",
    )
    .fetch_all(executor)
    .await
}

/// `RowNotFound` when the feed is gone or retired.
pub async fn feed_row<'e, E>(executor: E, id: &str) -> Result<FeedRow, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query_as(
        "SELECT email,sync_state,feed_local_origin AS local_origin
         FROM accounts WHERE id=? AND kind='rss' AND is_active=1",
    )
    .bind(id)
    .fetch_one(executor)
    .await
}

/// A poll that found nothing new.
pub async fn record_poll_unchanged<'e, E>(
    executor: E,
    id: &str,
    now: &str,
) -> Result<(), sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query("UPDATE accounts SET sync_status='idle',last_sync_error=NULL,last_sync_error_at=NULL,last_sync_at=?,updated_at=? WHERE id=?")
        .bind(now)
        .bind(now)
        .bind(id)
        .execute(executor)
        .await?;
    Ok(())
}

/// Point a feed at the address a page linked to, unless it changed during the
/// fetch. A permission for another origin does not move with the address.
pub async fn move_feed_address<'e, E>(
    executor: E,
    id: &str,
    from: &str,
    to: &str,
    to_origin: Option<&str>,
    now: &str,
) -> Result<(), sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query("UPDATE accounts SET email=?,feed_local_origin=CASE WHEN feed_local_origin=? THEN feed_local_origin END,updated_at=? WHERE id=? AND email=?")
        .bind(to)
        .bind(to_origin)
        .bind(now)
        .bind(id)
        .bind(from)
        .execute(executor)
        .await?;
    Ok(())
}

/// A poll that finished: its state, and the idle status.
pub async fn record_poll_success<'e, E>(
    executor: E,
    id: &str,
    sync_state: &str,
    now: &str,
) -> Result<(), sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query("UPDATE accounts SET sync_state=?,sync_status='idle',last_sync_error=NULL,last_sync_error_at=NULL,last_sync_at=?,updated_at=? WHERE id=?")
        .bind(sync_state)
        .bind(now)
        .bind(now)
        .bind(id)
        .execute(executor)
        .await?;
    Ok(())
}
