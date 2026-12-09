// Generated from Rust. Run pnpm ipc:generate.
export type ArchiveEntry = {
    /**
     * Position in the central directory; the key for reading the entry.
     */
    index: number;
    /**
     * The stored path, control and bidi characters removed. Never a filesystem path.
     */
    name: string;
    size: number;
    is_dir: boolean;
    encrypted: boolean;
    /**
     * The same classification the open-with-system gate applies.
     */
    executable: boolean;
    double_extension: boolean;
};
