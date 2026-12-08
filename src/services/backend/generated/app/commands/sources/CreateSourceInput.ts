// Generated from Rust. Run pnpm ipc:generate.
import type { JsonValue } from "../../../serde_json/JsonValue";
export type CreateSourceInput = {
    name: string;
    kind: string;
    identity: string;
    color?: string | null;
    config: JsonValue;
    /**
     * The person confirmed that this address is on their local network.
     */
    allow_local_network: boolean;
};
