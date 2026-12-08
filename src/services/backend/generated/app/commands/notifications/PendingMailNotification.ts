// Generated from Rust. Run pnpm ipc:generate.
export type PendingMailNotification = {
    event_id: string;
    thread_id: string;
    account_id: string;
    account_label: string;
    from_name: string | null;
    from_address: string;
    subject: string;
    preview: string;
    /**
     * Resolved for this account and sender: the account's override first,
     * then the global setting.
     */
    sound: boolean;
};
