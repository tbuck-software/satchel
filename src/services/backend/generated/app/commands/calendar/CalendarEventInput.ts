// Generated from Rust. Run pnpm ipc:generate.
import type { RecurrenceInput } from "../../../core/calendar/RecurrenceInput";
import type { RecurrenceScope } from "../../../core/calendar/RecurrenceScope";
export type CalendarEventInput = {
    id?: string | null;
    expected_updated_at?: string | null;
    account_id: string;
    title: string;
    description?: string | null;
    location?: string | null;
    starts_at: string;
    ends_at: string;
    all_day: boolean;
    attendees: Array<string>;
    send_invites: boolean;
    /**
     * Which occurrences of a series the change reaches.
     */
    scope: RecurrenceScope;
    /**
     * Minutes before the start; absent leaves the reminders alone.
     */
    reminders?: Array<number> | null;
    /**
     * Makes a new (or single) event repeat.
     */
    recurrence?: RecurrenceInput | null;
    /**
     * IANA zone the editor works in.
     */
    time_zone?: string | null;
};
