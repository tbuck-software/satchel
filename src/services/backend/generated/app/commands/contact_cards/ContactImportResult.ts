// Generated from Rust. Run pnpm ipc:generate.
export type ContactImportResult = {
    imported: number;
    /**
     * Cards whose address already belongs to a contact, or that were empty.
     */
    skipped: number;
    failed: number;
};
