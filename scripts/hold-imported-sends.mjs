import { execFileSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { devNull } from 'node:os';

/** @param {string} snapshot @param {string} statement */
function sqlite(snapshot, statement) {
  return execFileSync('sqlite3', ['-batch', '-bail', '-init', devNull, '-noheader', '-list', snapshot], {
    input: statement,
    encoding: 'utf8',
  }).trim();
}

/** @param {string} path */
function readSql(path) {
  return readFileSync(new URL(`../crates/satchel-core/src/${path}.sql`, import.meta.url), 'utf8');
}

/** Hold externally effective work before the Daily copy can be opened. @param {string} snapshot */
export function holdImportedSends(snapshot) {
  const queueColumns = sqlite(snapshot, "SELECT name FROM pragma_table_info('sync_queue');").split('\n');
  let holdSends = readSql('backup/hold_sends');
  if (!queueColumns.includes('submission_started_at')) {
    // Legacy snapshots cannot tell whether a claimed send reached the provider.
    holdSends = holdSends.replaceAll("submission_started_at IS NOT NULL", "status = 'sending'");
  }
  const accountColumns = sqlite(snapshot, "SELECT name FROM pragma_table_info('accounts');").split('\n');
  const hasProviders = accountColumns.includes('id') && accountColumns.includes('provider');
  const folderColumns = sqlite(snapshot, "SELECT name FROM pragma_table_info('folders');").split('\n');
  const threadColumns = sqlite(snapshot, "SELECT name FROM pragma_table_info('threads');").split('\n');
  const messageColumns = sqlite(snapshot, "SELECT name FROM pragma_table_info('messages');").split('\n');
  const taskColumns = sqlite(snapshot, "SELECT name FROM pragma_table_info('tasks');").split('\n');
  const tables = sqlite(
    snapshot,
    "SELECT name FROM sqlite_schema WHERE type = 'table';",
  ).split('\n');
  sqlite(snapshot, [
    'PRAGMA foreign_keys = ON;',
    'PRAGMA synchronous = EXTRA;',
    'BEGIN IMMEDIATE;',
    readSql('db/migrations/0198_restore_queue_failures'),
    readSql('backup/preserve_queue_failures'),
    holdSends,
    readSql('backup/hold_sent_copies'),
    readSql('db/migrations/0310_restore_work_quarantine'),
    hasProviders && accountColumns.includes('sync_state')
      ? readSql('backup/reset_outlook_delete_cursors') : '',
    hasProviders && ['account_id', 'full_path', 'remote_id', 'uidvalidity'].every((name) => folderColumns.includes(name))
      ? readSql('db/folders/invalidate_legacy_imap_rename') : '',
    readSql('backup/archive_sync_actions'),
    hasProviders && threadColumns.includes('account_id') && threadColumns.includes('remote_workflow_marker')
      ? readSql('backup/release_snooze_ownership') : '',
    tables.includes('workflow_marker_observations') ? readSql('backup/reset_marker_observations') : '',
    tables.includes('discarded_gmail_workflow_marker_refs') ? 'DELETE FROM discarded_gmail_workflow_marker_refs;' : '',
    messageColumns.includes('scheduled_for') ? readSql('backup/clear_draft_schedules') : '',
    messageColumns.includes('pending_folder_id') ? readSql('backup/release_mail_projections') : '',
    tables.includes('sender_sweep_rules') ? readSql('backup/hold_sender_sweep_rules') : '',
    tables.includes('mail_action_receipts') ? readSql('backup/hold_mail_action_receipts') : '',
    tables.includes('mail_merge_jobs') ? readSql('backup/pause_mail_merge') : '',
    tables.includes('ingest_effects') ? readSql('backup/skip_ingest_rules') : '',
    tables.includes('notification_outbox') ? readSql('backup/clear_notification_intents') : '',
    tables.includes('webhook_deliveries') ? readSql('backup/hold_webhook_deliveries') : '',
    tables.includes('calendar_series_splits') ? readSql('backup/hold_calendar_splits') : '',
    tables.includes('contact_cards') ? readSql('backup/hold_contact_writes') : '',
    tables.includes('managesieve_accounts') ? readSql('backup/hold_managesieve_pushes') : '',
    tables.includes('provider_rule_accounts') ? readSql('backup/hold_api_rule_pushes') : '',
    tables.includes('tasks') ? readSql('backup/hold_task_writes').replaceAll(
      'delete_confirmed_at IS NULL', taskColumns.includes('delete_confirmed_at') ? 'delete_confirmed_at IS NULL' : '1',
    ) : '',
    'COMMIT;',
  ].join('\n'));
}

/** Record the import time just before publishing the copy. @param {string} snapshot */
export function advanceImportedCutoff(snapshot) {
  const hasCutoff = sqlite(
    snapshot,
    "SELECT 1 FROM pragma_table_info('accounts') WHERE name = 'incoming_effects_cutoff';",
  );
  sqlite(snapshot, [
    'PRAGMA synchronous = EXTRA;',
    'BEGIN IMMEDIATE;',
    readSql('backup/record_incoming_cutoff').replaceAll('?1', "strftime('%Y-%m-%dT%H:%M:%fZ', 'now')"),
    hasCutoff ? readSql('backup/apply_incoming_cutoff') : '',
    "INSERT OR REPLACE INTO app_settings (key, value, updated_at) VALUES ('daily_import.awaiting_first_open', '1', datetime('now'));",
    'COMMIT;',
  ].join('\n'));
}
