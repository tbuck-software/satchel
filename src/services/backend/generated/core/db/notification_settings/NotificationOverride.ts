// Generated from Rust. Run pnpm ipc:generate.
export type NotificationOverride = {
    subject_id: string;
    /**
     * `None` inherits the global switch; `Some(false)` mutes the subject.
     */
    enabled: boolean | null;
    /**
     * "all" | "inbox" | "vip" | "off"; `None` inherits.
     */
    scope: string | null;
    sound: boolean | null;
};
