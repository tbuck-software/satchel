// Generated from Rust. Run pnpm ipc:generate.
import type { JsonValue } from "../../../serde_json/JsonValue";
export type TestImapConnectionInput = {
    email: string;
    config: JsonValue;
    /**
     * Names the setup this test belongs to; see `DiscoverAccountInput`.
     */
    setup_id?: string | null;
};
