// Generated from Rust. Run pnpm ipc:generate.
export type ContactGroupDto = {
    account_id: string;
    resource_name: string;
    name: string;
    /**
     * Google's own group: shown, never changed.
     */
    system: boolean;
    /**
     * The version shown, which a rename names.
     */
    etag: string | null;
};
