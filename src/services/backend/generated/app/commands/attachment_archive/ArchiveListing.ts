// Generated from Rust. Run pnpm ipc:generate.
import type { ArchiveEntry } from "./ArchiveEntry";
export type ArchiveListing = {
    entries: Array<ArchiveEntry>;
    /**
     * All entries in the archive, listed or not.
     */
    total_entries: number;
    /**
     * Entries larger than this are listed but cannot be previewed.
     */
    preview_limit_bytes: number;
};
