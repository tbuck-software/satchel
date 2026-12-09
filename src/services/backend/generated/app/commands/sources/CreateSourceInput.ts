// Generated from Rust. Run pnpm ipc:generate.
import type { JsonValue } from "../../../serde_json/JsonValue";
export type CreateSourceInput = {
    name: string;
    kind: string;
    identity: string;
    color?: string | null;
    config: JsonValue;
    /**
     * The local-network origin the person confirmed for this address.
     */
    local_network_origin?: string | null;
};
