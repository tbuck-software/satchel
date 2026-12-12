// Generated from Rust. Run pnpm ipc:generate.
/**
 * Only the preferences the user edited. An absent field leaves its stored value intact.
 */
export type NotificationPreferencesPatch = {
    enabled?: boolean;
    scope?: string;
    sound?: boolean;
    undo_send_seconds?: number;
    trash_auto_delete_days?: number;
    send_read_receipts?: boolean;
    body_window_days?: number;
    otp_auto_copy?: boolean;
    otp_archive_on_copy?: boolean;
};
