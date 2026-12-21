// Generated from Rust. Run pnpm ipc:generate.
import type { RichClipboardImageMode } from "./RichClipboardImageMode";
export type RichClipboardResult = {
    image_mode: RichClipboardImageMode;
    /**
     * Pictures on the clipboard.
     */
    images: number;
    /**
     * Pictures left out: unreadable, or past the limits.
     */
    skipped: number;
};
