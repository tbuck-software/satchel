/** Same rule as `notification_settings::normalize_email` in Rust: trim, ASCII lowercase. */
export function normalizeVipAddress(raw: string): string {
  return raw.trim().replace(/[A-Z]/g, (ch) => ch.toLowerCase());
}
