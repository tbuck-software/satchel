// Generated from Rust. Run pnpm ipc:generate.
export type PendingMobileNotification = {
    threadId: string | null;
    actionId: string | null;
    /**
     * The announced message, for a Reply.
     */
    messageId: string | null;
    /**
     * The banner was a chat's.
     */
    chat: boolean;
};
