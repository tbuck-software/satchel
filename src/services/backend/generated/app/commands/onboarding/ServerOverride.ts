// Generated from Rust. Run pnpm ipc:generate.
import type { MailSecurity } from "../../../core/providers/security/MailSecurity";
export type ServerOverride = {
    host: string;
    port: number;
    /**
     * `None`: the port decides, as it always did.
     */
    security?: MailSecurity | null;
};
