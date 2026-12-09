// Generated from Rust. Run pnpm ipc:generate.
import type { FeedPreviewItem } from "./FeedPreviewItem";
/**
 * What a feed address turns out to be, before anything is subscribed.
 */
export type FeedPreview = {
    /**
     * The feed itself; differs from the input when a page linked to it.
     */
    feed_url: string;
    title: string | null;
    items: Array<FeedPreviewItem>;
    /**
     * Set when `feed_url` is only readable with this local-network permission;
     * subscribing passes it on.
     */
    local_network_origin: string | null;
};
