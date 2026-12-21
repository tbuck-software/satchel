// Generated from Rust. Run pnpm ipc:generate.
export type RichClipboardImageInput = {
    /**
     * The name the picture is pasted under, extension included.
     */
    file_name: string;
    /**
     * A stored attachment; the backend reads its bytes.
     */
    attachment_id?: string | null;
    /**
     * Bytes the reader already holds (a selection's pictures).
     */
    data_base64?: string | null;
    mime_type?: string | null;
};
