// Generated from Rust. Run pnpm ipc:generate.
export type ContactImportResult = {
    imported: number;
    /**
     * Cards whose address already belongs to a contact, or that were empty.
     */
    skipped: number;
    failed: number;
    /**
     * Cards left out for being over a size or property bound.
     */
    oversized: number;
    /**
     * The file held more cards than one import takes.
     */
    truncated: boolean;
};
