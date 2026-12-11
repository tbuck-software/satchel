// Generated from Rust. Run pnpm ipc:generate.
export type TrayThreadDto = {
    id: string;
    sender_name: string;
    sender_address: string;
    subject: string;
    received_at: string;
    is_unread: boolean;
    otp_code?: string | null;
};
