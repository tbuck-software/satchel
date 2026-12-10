// Generated from Rust. Run pnpm ipc:generate.
import type { NotificationPermission } from "./NotificationPermission";
/**
 * What reminder settings show; also the shape of the mobile plugins' answer.
 */
export type ReminderStatus = {
    state: NotificationPermission;
    /**
     * Whether a scheduled reminder fires on the minute; only Android says no.
     */
    exactAlarms: boolean;
};
