// Generated from Rust. Run pnpm ipc:generate.
export type ServerScriptDto = {
    name: string;
    active: boolean;
    /**
     * `None` when it could not be read.
     */
    content: string | null;
    /**
     * `content` is only the start of the script.
     */
    truncated: boolean;
    /**
     * Satchel's active wrapper runs it after Satchel's own rules.
     */
    after_satchel: boolean;
};
