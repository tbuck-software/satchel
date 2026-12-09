// Generated from Rust. Run pnpm ipc:generate.
import type { SeriesSplitProgress } from "./SeriesSplitProgress";
/**
 * An unfinished split, with what was last seen of each half on the server.
 */
export type SeriesSplitStatus = {
    id: string;
    title: string;
    progress: SeriesSplitProgress;
    /**
     * `uncut`, `changed`, `cut`, `cut_elsewhere`, `gone` or `unknown`.
     */
    original: string;
    /**
     * `present`, `changed`, `absent`, `unknown` or `none` (a deletion).
     */
    continuation: string;
    /**
     * When each half was last read from the server.
     */
    original_seen_at: string | null;
    continuation_seen_at: string | null;
    /**
     * The calendar both halves live in.
     */
    calendar: string;
    /**
     * The first date of the new series.
     */
    split_at: string | null;
};
