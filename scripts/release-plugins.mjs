// @ts-check
/** Plugin folders a release with the plugin runtime ships. The rest of `plugins/` are development examples. */
export const RELEASE_PLUGINS = ['pgp-support'];

/**
 * Default releases carry no plugin runtime (the `plugins` Cargo feature is off,
 * ADR 0025) and therefore ship no plugins. Setting `SATCHEL_RELEASE_PLUGINS=1`
 * packages the list above; the matching build also needs `--features plugins`
 * and the JIT entitlement (`src-tauri/Entitlements.plugins.plist`).
 */
export function releaseShipsPlugins(env = process.env) {
  return env.SATCHEL_RELEASE_PLUGINS === '1';
}
