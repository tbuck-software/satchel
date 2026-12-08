// Generated from Rust. Run pnpm ipc:generate.
import type { MailSecurity } from "../../../core/providers/security/MailSecurity";
export type DiscoveredService = {
    kind: string;
    status: string;
    label: string;
    host: string | null;
    port: number | null;
    /**
     * The connection security the probe used, when one was stated.
     */
    security: MailSecurity | null;
    collections: number | null;
};
