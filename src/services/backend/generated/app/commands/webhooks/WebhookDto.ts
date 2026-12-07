// Generated from Rust. Run pnpm ipc:generate.
export type WebhookDto = {
    id: string;
    name: string;
    url: string;
    events_json: string;
    enabled: number;
    filter_json: string;
    include_preview: number;
    /**
     * Whether a signing secret is stored. The secret itself never leaves the backend.
     */
    has_secret: boolean;
    last_delivery_at: string | null;
    /**
     * `delivered` or `failed`; `None` before the first attempt.
     */
    last_delivery_status: string | null;
    /**
     * A code: `http <status>`, `timeout`, `connect` or `request`.
     */
    last_error: string | null;
    failed_count: number;
    pending_count: number;
    created_at: string;
    updated_at: string;
};
