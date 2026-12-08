// Generated from Rust. Run pnpm ipc:generate.
export type PlatformDataResult = {
    path: string;
    table_count: number;
    row_count: number;
    /**
     * Rows an import refused because they failed the checks the settings UI
     * applies (rules, webhooks, feed URLs). Always 0 for an export.
     */
    skipped_count: number;
    /**
     * Rows imported switched off: forward rules, webhooks and plugin
     * permissions stay off until the person turns them on. Always 0 for an
     * export.
     */
    held_back_count: number;
};
