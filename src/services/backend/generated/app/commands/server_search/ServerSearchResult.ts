// Generated from Rust. Run pnpm ipc:generate.
import type { ServerSearchHit } from "./ServerSearchHit";
export type ServerSearchResult = {
    hits: Array<ServerSearchHit>;
    /**
     * Operators the provider cannot check; that part was not asked.
     */
    unsupported: Array<string>;
};
