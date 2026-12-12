import { execFileSync } from 'node:child_process';
import { mkdtempSync, readdirSync, readFileSync, rmSync } from 'node:fs';
import { devNull, tmpdir } from 'node:os';
import { join } from 'node:path';
import { describe, expect, it } from 'vitest';
import { advanceImportedCutoff, holdImportedSends } from './hold-imported-sends.mjs';

const importScript = readFileSync(new URL('./import-daily-data.mjs', import.meta.url), 'utf8');
const migrations = new URL('../crates/satchel-core/src/db/migrations/', import.meta.url);

/** @param {(input: string) => string} sql @param {string} [lastMigration] */
function migrateSnapshot(sql, lastMigration) {
  const statements = readdirSync(migrations)
    .filter((name) => name.endsWith('.sql') && (!lastMigration || name <= lastMigration))
    .sort()
    .map((name) => readFileSync(new URL(name, migrations), 'utf8'));
  sql(['BEGIN', ...statements, 'COMMIT'].join('\n;\n'));
}

/** @param {(path: string, sql: (input: string) => string) => void} test */
function withSnapshot(test) {
  const folder = mkdtempSync(join(tmpdir(), 'satchel-import-test-'));
  const path = join(folder, 'satchel.db');
  /** @param {string} input */
  const sql = (input) => execFileSync('sqlite3', ['-batch', '-bail', '-init', devNull, path], { input, encoding: 'utf8' }).trim();
  try {
    test(path, sql);
  } finally {
    rmSync(folder, { recursive: true, force: true });
  }
}

describe('Stable to Daily work holding', () => {
  it('holds only the copied queue before switching the Daily database', () => {
    const snapshot = importScript.indexOf('sqliteLiteral(tempDb)');
    const hold = importScript.indexOf('holdImportedSends(tempDb)');
    expect(hold).toBeGreaterThan(snapshot);
    const activation = importScript.indexOf('advanceImportedCutoff(tempDb)');
    expect(activation).toBeGreaterThan(hold);
    expect(activation).toBeLessThan(importScript.indexOf('renameSync(tempDb, dailyDb)'));
  });

  it('holds direct sends, forwards and merges without deleting draft data', () => withSnapshot((path, sql) => {
    sql(`
      CREATE TABLE accounts (id PRIMARY KEY);
      CREATE TABLE sync_queue (
        id PRIMARY KEY, action_type, payload, status, last_error, submission_started_at,
        account_id DEFAULT 'account', retry_count DEFAULT 0, created_at DEFAULT '', updated_at DEFAULT ''
      );
      INSERT INTO sync_queue (id, action_type, payload, status, last_error, submission_started_at) VALUES
        ('1', 'send_message', 'queued draft', 'scheduled', NULL, NULL),
        ('2', 'send_message', 'copied draft', 'sending', NULL, 'started'),
        ('3', 'rule_forward', 'forward source', 'pending', NULL, NULL),
        ('4', 'send_message', 'older draft', 'failed', 'network offline', NULL),
        ('5', 'sync_draft', 'upload draft', 'pending', NULL, NULL),
        ('6', 'remote_mutation', '{"kind":"append_sent","raw_base64":"bWFpbA=="}', 'sending', NULL, NULL),
        ('7', 'remote_mutation', '{"kind":"flags","refs":[{"remote_id":"1","source_folder":"INBOX","kind":"append_sent"}],"read":true}', 'pending', NULL, NULL),
        ('8', 'remote_mutation', 'malformed append_sent payload', 'failed', 'old error', NULL);
      CREATE TABLE messages (is_draft, scheduled_for, body_text);
      INSERT INTO messages VALUES (1, '2099-01-01', 'draft text');
      CREATE TABLE mail_merge_jobs (status, pause_reason);
      INSERT INTO mail_merge_jobs VALUES ('running', NULL), ('completed', NULL);
      CREATE TABLE ingest_effects (run_rules);
      INSERT INTO ingest_effects VALUES (1);
      CREATE TABLE notification_outbox (message_id, state);
      INSERT INTO notification_outbox VALUES
        ('unread', 'pending'), ('claimed', 'dispatching'),
        ('shown', 'delivered'), ('muted', 'dismissed');
    `);

    holdImportedSends(path);

    expect(sql('SELECT status, payload FROM sync_queue ORDER BY id;')).toBe([
      'failed|queued draft',
      'delivery_unknown|copied draft',
      'failed|forward source',
      'failed|older draft',
      'failed|{"kind":"append_sent","raw_base64":"bWFpbA=="}',
    ].join('\n'));
    expect(sql('SELECT queue_id, status, payload FROM restored_sync_actions ORDER BY queue_id;')).toBe([
      '5|pending|upload draft',
      '7|pending|{"kind":"flags","refs":[{"remote_id":"1","source_folder":"INBOX","kind":"append_sent"}],"read":true}',
      '8|failed|malformed append_sent payload',
    ].join('\n'));
    expect(sql("SELECT last_error FROM sync_queue WHERE id = '4';")).toBe('backend.errors.outgoingSendHeldAfterRestore');
    expect(sql("SELECT last_error FROM sync_queue WHERE id = '6';")).toBe('backend.errors.sentCopyHeldAfterRestore');
    expect(sql("SELECT last_error FROM restored_sync_actions WHERE queue_id = '8';")).toBe('old error');
    expect(sql('SELECT queue_id, error FROM restored_queue_failures;')).toBe('4|network offline');
    expect(sql('SELECT scheduled_for, body_text FROM messages;')).toBe('|draft text');
    expect(sql('SELECT status, pause_reason FROM mail_merge_jobs;')).toBe('paused|restart\ncompleted|');
    expect(sql('SELECT run_rules FROM ingest_effects;')).toBe('0');
    expect(sql('SELECT message_id FROM notification_outbox ORDER BY message_id;')).toBe('muted\nshown');
  }));

  it('re-reads only Outlook folders whose local permanent delete was held', () => withSnapshot((path, sql) => {
    migrateSnapshot(sql);
    sql(`
      INSERT INTO accounts (id, display_name, email, provider, config, credentials_ref, created_at, updated_at, sync_state)
      VALUES ('acc', 'Account', 'a@example.test', 'outlook', '{}', '', '', '',
              '{"cursors":{"inbox":"a","trash.id":"b"},"folder_snapshot_at":{"inbox":"before"}}'),
             ('other', 'Other', 'b@example.test', 'outlook', '{}', '', '', '', '{"cursors":{"trash.id":"c"}}');
      INSERT INTO sync_queue (id, account_id, action_type, payload, status, created_at, updated_at)
      VALUES ('delete', 'acc', 'remote_mutation', '{"kind":"delete","refs":[{"source_folder":"trash.id","remote_id":"m"}]}', 'sending', '', ''),
             ('flags', 'acc', 'remote_mutation', '{"kind":"flags","refs":[{"source_folder":"inbox"}]}', 'failed', '', ''),
             ('bad', 'acc', 'remote_mutation', 'malformed', 'failed', '', '');
    `);
    holdImportedSends(path);
    expect(JSON.parse(sql("SELECT sync_state FROM accounts WHERE id = 'acc';"))).toEqual({
      cursors: { inbox: 'a' }, folder_snapshot_at: { inbox: 'before' },
    });
    expect(sql("SELECT sync_state FROM accounts WHERE id = 'other';")).toBe('{"cursors":{"trash.id":"c"}}');
    expect(sql('SELECT count(*) FROM sync_queue;')).toBe('0');
  }), 30_000);

  it('advances the copied incoming cutoff without replacing a later one or changing sync history', () => withSnapshot((path, sql) => {
    sql(`
      CREATE TABLE sync_queue (id PRIMARY KEY, action_type, payload, status, last_error);
      CREATE TABLE app_settings (key PRIMARY KEY, value, updated_at);
      CREATE TABLE accounts (id, created_at, last_sync_at, incoming_effects_cutoff);
      INSERT INTO accounts VALUES
        ('old', '2025-01-01', '2026-01-01', '2026-01-02T00:00:00Z'),
        ('future', '2025-01-01', '2026-01-01', '2099-01-01T01:00:00+01:00');
    `);
    advanceImportedCutoff(path);
    expect(sql("SELECT julianday(incoming_effects_cutoff) > julianday('2026-01-02') FROM accounts WHERE id = 'old';")).toBe('1');
    expect(sql("SELECT incoming_effects_cutoff FROM accounts WHERE id = 'future';")).toBe('2099-01-01T01:00:00+01:00');
    expect(sql('SELECT DISTINCT last_sync_at FROM accounts;')).toBe('2026-01-01');
    expect(sql("SELECT value FROM app_settings WHERE key = 'daily_import.awaiting_first_open';")).toBe('1');
  }));

  it('accepts older snapshots without merge tables or submission markers', () => withSnapshot((path, sql) => {
    sql(`
      CREATE TABLE sync_queue (
        id PRIMARY KEY, action_type, payload, status, last_error,
        account_id DEFAULT 'account', retry_count DEFAULT 0, created_at DEFAULT '', updated_at DEFAULT ''
      );
      INSERT INTO sync_queue (id, action_type, payload, status, last_error) VALUES
        ('1', 'send_message', 'old draft', 'sending', NULL),
        ('2', 'remote_mutation', '{"kind":"append_sent","raw_base64":"bWFpbA=="}', 'pending', NULL);
      CREATE TABLE app_settings (key PRIMARY KEY, value, updated_at);
      CREATE TABLE accounts (id PRIMARY KEY, created_at, last_sync_at);
      INSERT INTO accounts VALUES
        ('old', '2025-01-01', '2026-01-01'),
        ('future', '2025-01-01', '2099-01-01T01:00:00+01:00');
    `);
    holdImportedSends(path);
    expect(sql('SELECT status, payload FROM sync_queue ORDER BY status;')).toBe(
      'delivery_unknown|old draft\nfailed|{"kind":"append_sent","raw_base64":"bWFpbA=="}',
    );
    advanceImportedCutoff(path);
    const cutoff = sql("SELECT value FROM app_settings WHERE key = 'restore.incoming_effects_cutoff';");
    expect(cutoff).toMatch(/T.*Z$/);
    sql('ALTER TABLE accounts ADD COLUMN incoming_effects_cutoff TEXT;');
    sql(readFileSync(new URL('../crates/satchel-core/src/backup/apply_incoming_cutoff.sql', import.meta.url), 'utf8'));
    expect(sql("SELECT incoming_effects_cutoff FROM accounts WHERE id = 'old';")).toBe(cutoff);
    expect(sql("SELECT incoming_effects_cutoff FROM accounts WHERE id = 'future';")).toBe('2099-01-01T01:00:00+01:00');
    expect(sql("SELECT value FROM app_settings WHERE key = 'restore.incoming_effects_cutoff';")).toBe('');
  }));

  it('holds claimable work from a migrated SQLite snapshot and keeps new jobs eligible', () => withSnapshot((path, sql) => {
    migrateSnapshot(sql);
    sql(`
      INSERT INTO accounts (id, display_name, email, provider, config, credentials_ref, created_at, updated_at)
      VALUES ('acc', 'Account', 'a@example.test', 'imap', '{}', '', '', '');
      INSERT INTO sync_queue (id, account_id, action_type, payload, status, created_at, updated_at, last_error)
      VALUES ('delete', 'acc', 'remote_mutation', '{"kind":"delete_folder","path":"Projects"}', 'pending', '', '', NULL),
             ('flags', 'acc', 'remote_mutation', '{"kind":"flags","refs":[]}', 'failed', '', '', 'network offline'),
             ('rules', 'acc', 'server_rules_sync', '{"generation":1}', 'sending', '', '', NULL);
      INSERT INTO local_webhooks (id, url, created_at, updated_at)
      VALUES ('hook', 'https://example.test/hook', '', '');
      INSERT INTO webhook_deliveries (id, webhook_id, event_name, idempotency_key, payload_json,
          status, next_attempt_at, created_at, updated_at)
      VALUES ('pending', 'hook', 'mail:new', 'first', '{"x":1}', 'pending', '2000-01-01', '', ''),
             ('sending', 'hook', 'mail:new', 'second', '{"x":2}', 'sending', '2000-01-01', '', '');
      INSERT INTO calendar_series_splits (id, account_id, provider, calendar_ref, series_uid,
          master_ref, title, state, plan_json, created_at, updated_at)
      VALUES ('split', 'acc', 'caldav', 'cal', 'uid', 'master', 'Series', 'planned', '{"x":3}', '', '');
      INSERT INTO managesieve_accounts (account_id, enabled, updated_at) VALUES ('acc', 1, '');
      INSERT INTO task_lists (id, account_id, provider, remote_id, created_at, updated_at)
      VALUES ('work', 'acc', 'caldav', 'cal', '', '');
      INSERT INTO tasks (id, list_id, uid, title, remote_id, remote_version, pending_op,
           delete_confirmed_at, created_at, updated_at)
      VALUES ('new', 'work', 'new', 'Local task', NULL, NULL, 'create', NULL, '', ''),
             ('edit', 'work', 'edit', 'Edited task', 'edit.ics', 'v1', 'update', NULL, '', ''),
             ('delete', 'work', 'delete', 'Remote task', 'delete.ics', 'v1', 'delete', NULL, '', ''),
             ('done-delete', 'work', 'done', 'Deleted task', 'done.ics', 'v1', 'delete', '2020-01-01', '', '');
      INSERT INTO mail_action_receipts (id, state, created_at) VALUES ('undo', 'requested', '');
    `);

    holdImportedSends(path);
    holdImportedSends(path);
    expect(sql("SELECT id FROM sync_queue WHERE status IN ('pending', 'scheduled', 'sending', 'failed');")).toBe('');
    expect(sql("SELECT queue_id, status, last_error FROM restored_sync_actions WHERE action_type NOT LIKE 'task_%' ORDER BY queue_id;")).toBe(
      'delete|pending|\nflags|failed|network offline\nrules|sending|',
    );
    expect(sql("SELECT id FROM webhook_deliveries WHERE status IN ('pending', 'sending');")).toBe('');
    expect(sql('SELECT status, idempotency_key, payload_json FROM webhook_deliveries ORDER BY id;')).toBe(
      'held_after_restore|first|{"x":1}\nheld_after_restore|second|{"x":2}',
    );
    expect(sql("SELECT id FROM calendar_series_splits WHERE state <> 'reverted' AND halted IS NULL;")).toBe('');
    expect(sql('SELECT halted, plan_json FROM calendar_series_splits;')).toBe('attention|{"x":3}');
    expect(sql('SELECT account_id FROM restored_rule_accounts;')).toBe('acc');
    expect(sql("SELECT title FROM tasks WHERE list_id = 'tasks-local-default' ORDER BY title;")).toBe('Edited task\nLocal task');
    expect(sql("SELECT id FROM tasks WHERE pending_op IS NOT NULL AND delete_confirmed_at IS NULL;")).toBe('');
    expect(sql("SELECT action_type FROM restored_sync_actions WHERE action_type LIKE 'task_%' ORDER BY action_type;")).toBe('task_create\ntask_delete\ntask_update');
    expect(sql("SELECT remote_version FROM tasks WHERE id = 'edit';")).toBe('');
    expect(sql("SELECT state FROM mail_action_receipts WHERE id = 'undo';")).toBe('conflicted');

    sql(`
      INSERT INTO sync_queue (id, account_id, action_type, payload, status, created_at, updated_at)
      VALUES ('delete', 'acc', 'remote_mutation', '{"kind":"delete_folder","path":"New"}', 'pending', '', '');
    `);
    expect(sql("SELECT id FROM sync_queue WHERE status = 'pending';")).toBe('delete');
    sql("PRAGMA foreign_keys = ON; DELETE FROM accounts WHERE id = 'acc';");
    expect(sql('SELECT count(*) FROM restored_sync_actions;')).toBe('0');
    expect(sql('SELECT count(*) FROM restored_rule_accounts;')).toBe('0');
  }), 30_000);

  it('keeps IMAP timers local and withdraws unconfirmed legacy folder identities', () => withSnapshot((path, sql) => {
    migrateSnapshot(sql);
    sql(`
      INSERT INTO accounts (id, display_name, email, provider, config, credentials_ref, created_at, updated_at)
      VALUES ('acc', 'Account', 'a@example.test', 'imap', '{}', '', '', ''),
             ('gmail', 'Gmail', 'g@example.test', 'gmail', '{}', '', '', '');
      INSERT INTO folders (id, account_id, name, full_path, folder_type, uidvalidity, created_at, updated_at)
      VALUES ('new', 'acc', 'New', 'New', 'custom', 71, '', ''),
             ('child', 'acc', 'Child', 'New/Child', 'custom', 72, '', ''),
             ('other', 'acc', 'Newer', 'Newer', 'custom', 73, '', '');
      INSERT INTO sync_queue (id, account_id, action_type, payload, status, created_at, updated_at)
      VALUES ('rename', 'acc', 'remote_mutation', '{"kind":"rename_folder","from_path":"Old","to_path":"New"}', 'failed', '', '');
      INSERT INTO threads (id, account_id, last_message_date, workflow_state, snooze_until, remote_workflow_marker, created_at, updated_at)
      VALUES ('a', 'acc', '', 'snoozed', '2030-01-01', 'snoozed:1:2030-01-01T00:00:00Z', '', ''),
             ('b', 'acc', '', 'snoozed', '2030-01-02', 'snoozed:2:2030-01-02T00:00:00Z', '', ''),
             ('c', 'gmail', '', 'snoozed', '2030-01-03', 'snoozed:1:2030-01-03T00:00:00Z', '', '');
      INSERT INTO discarded_gmail_workflow_marker_refs VALUES ('c', 'gmail', 'mail');
    `);
    holdImportedSends(path);
    holdImportedSends(path);
    expect(sql('SELECT id, uidvalidity FROM folders ORDER BY id;')).toBe('child|\nnew|\nother|73');
    expect(sql('SELECT queue_id FROM restored_sync_actions;')).toBe('rename');
    expect(sql('SELECT count(*) FROM discarded_gmail_workflow_marker_refs;')).toBe('0');
    expect(sql('SELECT snooze_until, remote_workflow_marker FROM threads ORDER BY id;')).toBe([
      '2030-01-01|snoozed:1:', '2030-01-02|snoozed:2:', '2030-01-03|snoozed:1:2030-01-03T00:00:00Z',
    ].join('\n'));
  }), 30_000);

  it('holds all copied sender sweeps without changing their settings or holding new rules', () => withSnapshot((path, sql) => {
    migrateSnapshot(sql);
    sql(`
      INSERT INTO accounts (id, display_name, email, provider, config, credentials_ref, created_at, updated_at)
      VALUES ('acc', 'Account', 'a@example.test', 'imap', '{}', '', '', '');
      INSERT INTO folders (id, account_id, name, full_path, folder_type, created_at, updated_at)
      VALUES ('inbox', 'acc', 'INBOX', 'INBOX', 'inbox', '', ''),
             ('news', 'acc', 'News', 'News', 'custom', '', '');
      INSERT INTO threads (id, account_id, last_message_date, workflow_state, created_at, updated_at)
      VALUES ('thread', 'acc', '2020-01-01', 'inbox', '', '');
      INSERT INTO messages (id, account_id, folder_id, pending_folder_id, thread_id, from_address, to_addresses, date, created_at, updated_at)
      VALUES ('message', 'acc', 'inbox', 'news', 'thread', 'news@example.test', '[]', '2020-01-01', '', '');
      INSERT INTO sender_sweep_rules (id, account_id, sender_email, action, older_than_days, keep_latest,
                                     target_folder_id, last_run_at, last_swept_count, created_at, updated_at)
      VALUES ('move', 'acc', 'news@example.test', 'move', NULL, 1, 'news', '2025-01-01', 2, '', ''),
             ('archive', 'acc', 'archive@example.test', 'archive', 30, 0, NULL, NULL, 0, '', ''),
             ('trash', 'acc', 'trash@example.test', 'trash', 10, 0, NULL, NULL, 0, '', '');
    `);
    const rules = sql('SELECT * FROM sender_sweep_rules ORDER BY id;');
    holdImportedSends(path);
    holdImportedSends(path);
    expect(sql('SELECT folder_id, pending_folder_id FROM messages;')).toBe('inbox|');
    expect(sql('SELECT rule_id FROM restored_sweep_rules ORDER BY rule_id;')).toBe('archive\nmove\ntrash');
    expect(sql('SELECT * FROM sender_sweep_rules ORDER BY id;')).toBe(rules);
    sql(`
      PRAGMA foreign_keys = ON;
      INSERT INTO sender_sweep_rules (id, account_id, sender_email, action, created_at, updated_at)
      VALUES ('fresh', 'acc', 'fresh@example.test', 'archive', '', '');
      DELETE FROM sender_sweep_rules WHERE id = 'archive';
    `);
    expect(sql('SELECT rule_id FROM restored_sweep_rules ORDER BY rule_id;')).toBe('move\ntrash');
  }), 30_000);

  it('holds a legacy task snapshot from before delete confirmation was recorded', () => withSnapshot((path, sql) => {
    migrateSnapshot(sql, '0140_tasks.sql');
    sql(`
      INSERT INTO accounts (id, display_name, email, provider, config, credentials_ref, created_at, updated_at)
      VALUES ('acc', 'Account', 'a@example.test', 'imap', '{}', '', '', '');
      INSERT INTO task_lists (id, account_id, provider, remote_id, created_at, updated_at)
      VALUES ('work', 'acc', 'caldav', 'cal', '', '');
      INSERT INTO tasks (id, list_id, uid, title, pending_op, created_at, updated_at)
      VALUES ('task', 'work', 'task', 'Unsent work', 'create', '', '');
    `);
    holdImportedSends(path);
    expect(sql("SELECT list_id, title, pending_op FROM tasks WHERE id = 'task';")).toBe(
      'tasks-local-default|Unsent work|',
    );
    expect(sql('SELECT action_type FROM restored_sync_actions;')).toBe('task_create');
  }), 30_000);
});
