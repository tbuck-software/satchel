// Generated from Rust. Run pnpm ipc:generate.
export type ContactDestinationDto = {
    account_id: string;
    email: string;
    provider: string;
    /**
     * Whether the stored sign-in may write contacts; false asks for consent.
     */
    can_write: boolean;
};
