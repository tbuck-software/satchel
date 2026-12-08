// Generated from Rust. Run pnpm ipc:generate.
/**
 * Who files the Sent copy of a mail submitted over SMTP.
 *
 * Stored as `smtp.sent_copy` in the account config; absent means `auto`.
 */
export type SentCopyMode = "auto" | "append" | "skip";
