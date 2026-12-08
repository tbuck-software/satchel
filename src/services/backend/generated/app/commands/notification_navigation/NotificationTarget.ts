// Generated from Rust. Run pnpm ipc:generate.
import type { NotificationAction } from "./NotificationAction";
export type NotificationTarget = {
    thread_id: string;
    /**
     * The verified message a `reply` answers.
     */
    message_id: string | null;
    action: NotificationAction;
};
