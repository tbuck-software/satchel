// Generated from Rust. Run pnpm ipc:generate.
import type { JsonValue } from "../../../serde_json/JsonValue";
export type TraySnapshotDto = {
    new_threads: Array<JsonValue>;
    upcoming_events: Array<JsonValue>;
    otp_archive_on_copy: boolean;
};
