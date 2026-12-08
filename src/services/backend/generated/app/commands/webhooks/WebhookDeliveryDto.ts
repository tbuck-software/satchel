// Generated from Rust. Run pnpm ipc:generate.
export type WebhookDeliveryDto = {
    id: string;
    event_name: string;
    status: string;
    attempt_count: number;
    last_error: string | null;
    created_at: string;
    updated_at: string;
};
