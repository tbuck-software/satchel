// Generated from Rust. Run pnpm ipc:generate.
export type NotificationOverride = {
    subject_id: string;
    /**
     * `None` inherits the global switch; `Some(false)` mutes the subject.
     */
    enabled: boolean | null;
    /**
     * "inbox" | "vip" | "off"; `None` inherits. There is no per-account "all".
     */
    scope: string | null;
    sound: boolean | null;
};
