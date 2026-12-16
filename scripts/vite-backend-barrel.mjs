import { readFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const BACKEND_DIR = path.join(ROOT, 'src', 'services', 'backend');
const BARREL_FILE = path.join(BACKEND_DIR, 'index.ts');

/**
 * Builds a map from every runtime value exported by `src/services/backend/index.ts`
 * to its owning submodule specifier (`@/services/backend/<module>`).
 *
 * Production builds only: Vitest keeps importing `@/services/backend` so
 * `vi.mock('@/services/backend', ...)` continues to intercept every call.
 * In production, Rolldown previously merged every submodule re-exported by the
 * barrel into shared chunks imported by `index.html`, dragging composer,
 * calendar, security, backup and contacts IPC wrappers into first paint.
 */
function buildExportMap() {
  const indexSource = readFileSync(BARREL_FILE, 'utf8');
  /** @type {Map<string, string>} */
  const map = new Map();
  for (const match of indexSource.matchAll(/export\s+\*\s+from\s+['"]\.\/([^'"]+)['"]/g)) {
    const sub = match[1];
    if (!sub) continue;
    const file = path.join(BACKEND_DIR, `${sub}.ts`);
    const source = readFileSync(file, 'utf8');
    const specifier = `@/services/backend/${sub}`;
    for (const m of source.matchAll(/export\s+(?:async\s+)?(?:function|const|let|var|class)\s+([A-Za-z0-9_$]+)/g)) {
      if (m[1]) map.set(m[1], specifier);
    }
    for (const m of source.matchAll(/export\s+\{([^}]+)\}(?:\s+from\s+['"][^'"]+['"])?/g)) {
      if (!m[1]) continue;
      for (const part of m[1].split(',')) {
        const cleaned = part.trim();
        if (!cleaned || cleaned.startsWith('type ')) continue;
        const asMatch = /^(?:type\s+)?[A-Za-z0-9_$]+\s+as\s+([A-Za-z0-9_$]+)$/.exec(cleaned);
        const name = asMatch ? asMatch[1] : cleaned;
        if (name && /^[A-Za-z0-9_$]+$/.test(name)) map.set(name, specifier);
      }
    }
  }
  return map;
}

const IMPORT_BARREL_RE = /import\s*\{([^}]+)\}\s*from\s*(['"])@\/services\/backend\2\s*;?/g;

/**
 * Rewrites `import { a, b } from '@/services/backend'` into direct submodule
 * imports during production builds so Rolldown can place each domain module
 * exclusively in the chunks that actually use it.
 *
 * @returns {import('vite').Plugin}
 */
export function splitBackendBarrel() {
  /** @type {Map<string, string> | null} */
  let exportMap = null;
  let enabled = false;

  return {
    name: 'satchel-split-backend-barrel',
    enforce: 'pre',
    configResolved(config) {
      enabled = config.command === 'build';
      if (enabled) exportMap = buildExportMap();
    },
    transform(code, id) {
      if (!enabled || !exportMap) return null;
      const [file] = id.split('?');
      if (!file || !file.startsWith(path.join(ROOT, 'src') + path.sep)) return null;
      if (!code.includes('@/services/backend')) return null;

      let changed = false;
      const next = code.replace(IMPORT_BARREL_RE, (full, body) => {
        /** @type {Map<string, string[]>} */
        const byTarget = new Map();
        const rawSpecs = body.split(',').map((/** @type {string} */ s) => s.trim()).filter(Boolean);
        for (const spec of rawSpecs) {
          if (spec.startsWith('type ')) {
            // Strip type-only specifiers during production build; keeping
            // `import { type X } from '@/services/backend'` causes Rolldown to
            // preserve a bare side-effect import of the barrel.
            continue;
          }
          const asMatch = /^([A-Za-z0-9_$]+)\s+as\s+([A-Za-z0-9_$]+)$/.exec(spec);
          const importedName = asMatch ? asMatch[1] : spec;
          const target = importedName ? exportMap?.get(importedName) : undefined;
          if (!target) {
            // Unknown symbol (likely a type imported without `type` keyword) — keep untouched.
            return full;
          }
          const list = byTarget.get(target) ?? [];
          list.push(spec);
          byTarget.set(target, list);
        }
        changed = true;
        if (byTarget.size === 0) return '';
        return [...byTarget.entries()]
          .map(([target, specs]) => `import { ${specs.join(', ')} } from '${target}';`)
          .join('\n');
      });

      return changed ? { code: next, map: null } : null;
    },
  };
}
