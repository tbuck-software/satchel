// Generated from Rust. Run pnpm ipc:generate.
import type { RichClipboardImageInput } from "./RichClipboardImageInput";
export type RichClipboardInput = {
    text: string;
    /**
     * Images appear as `satchel-clipboard:<index into images>`.
     */
    html?: string | null;
    images: Array<RichClipboardImageInput>;
};
