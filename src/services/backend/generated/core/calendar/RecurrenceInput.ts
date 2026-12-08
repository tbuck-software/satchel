// Generated from Rust. Run pnpm ipc:generate.
/**
 * The rule as the editor sends it.
 */
export type RecurrenceInput = {
    /**
     * "daily", "weekly", "monthly" or "yearly".
     */
    frequency: string;
    interval: number;
    /**
     * Weekly only: "MO" … "SU". Empty means the weekday of the start.
     */
    weekdays: Array<string>;
    /**
     * The last day, `YYYY-MM-DD`.
     */
    until?: string | null;
    count?: number | null;
};
