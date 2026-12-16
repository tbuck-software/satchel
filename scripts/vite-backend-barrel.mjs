import { readFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import ts from 'typescript';

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const SRC_ROOT_POSIX = `${ROOT.replace(/\\/g, '/')}/src/`;
const BACKEND_DIR = path.join(ROOT, 'src', 'services', 'backend');
const BARREL_FILE = path.join(BACKEND_DIR, 'index.ts');

/**
 * Checks whether a TypeScript AST node carries the `export` modifier.
 * @param {ts.Node} node
 */
function hasExportModifier(node) {
  return ts.canHaveModifiers(node)
    && Boolean(ts.getModifiers(node)?.some((m) => m.kind === ts.SyntaxKind.ExportKeyword));
}

/**
 * Collects runtime value exports declared or re-exported by a backend submodule
 * using the TypeScript parser (ignores type-only exports, comments, and strings).
 *
 * @param {string} sourceText
 * @param {string} fileName
 * @returns {string[]}
 */
export function collectValueExports(sourceText, fileName) {
  const sf = ts.createSourceFile(fileName, sourceText, ts.ScriptTarget.Latest, false, ts.ScriptKind.TS);
  /** @type {string[]} */
  const names = [];

  for (const stmt of sf.statements) {
    if (ts.isFunctionDeclaration(stmt) || ts.isClassDeclaration(stmt) || ts.isEnumDeclaration(stmt)) {
      if (hasExportModifier(stmt) && stmt.name) names.push(stmt.name.text);
      continue;
    }
    if (ts.isVariableStatement(stmt) && hasExportModifier(stmt)) {
      for (const decl of stmt.declarationList.declarations) {
        if (ts.isIdentifier(decl.name)) names.push(decl.name.text);
      }
      continue;
    }
    if (ts.isExportDeclaration(stmt) && !stmt.isTypeOnly && stmt.exportClause && ts.isNamedExports(stmt.exportClause)) {
      for (const el of stmt.exportClause.elements) {
        if (el.isTypeOnly) continue;
        names.push(el.name.text);
      }
    }
  }
  return names;
}

/**
 * Builds a map from every runtime value exported by `src/services/backend/index.ts`
 * to its owning submodule specifier (`@/services/backend/<module>`).
 *
 * @returns {Map<string, string>}
 */
export function buildExportMap() {
  const indexSource = readFileSync(BARREL_FILE, 'utf8');
  const sf = ts.createSourceFile(BARREL_FILE, indexSource, ts.ScriptTarget.Latest, false, ts.ScriptKind.TS);
  /** @type {Map<string, string>} */
  const map = new Map();

  for (const stmt of sf.statements) {
    if (!ts.isExportDeclaration(stmt) || stmt.isTypeOnly || stmt.exportClause) continue;
    if (!stmt.moduleSpecifier || !ts.isStringLiteral(stmt.moduleSpecifier)) continue;
    const raw = stmt.moduleSpecifier.text;
    if (!raw.startsWith('./')) continue;
    const sub = raw.slice(2);
    const file = path.join(BACKEND_DIR, `${sub}.ts`);
    const source = readFileSync(file, 'utf8');
    const specifier = `@/services/backend/${sub}`;
    for (const name of collectValueExports(source, file)) {
      map.set(name, specifier);
    }
  }
  return map;
}

/**
 * Rewrites `import { a, b } from '@/services/backend'` declarations into direct
 * submodule imports using the TypeScript AST so comments and string literals
 * are never touched.
 *
 * @param {string} code
 * @param {Map<string, string>} exportMap
 * @param {{ fileName?: string; warn?: (message: string) => void }} [options]
 * @returns {string | null}
 */
export function rewriteBackendBarrelImports(code, exportMap, options = {}) {
  if (!code.includes('@/services/backend')) return null;
  const fileName = options.fileName ?? 'module.ts';
  const sf = ts.createSourceFile(fileName, code, ts.ScriptTarget.Latest, true, ts.ScriptKind.TS);
  /** @type {Array<{ start: number; end: number; text: string }>} */
  const edits = [];

  for (const stmt of sf.statements) {
    if (!ts.isImportDeclaration(stmt)) continue;
    if (!ts.isStringLiteral(stmt.moduleSpecifier)) continue;
    if (stmt.moduleSpecifier.text !== '@/services/backend') continue;

    const clause = stmt.importClause;
    if (!clause) continue;
    if (clause.isTypeOnly) {
      edits.push({ start: stmt.getStart(sf), end: stmt.getEnd(), text: '' });
      continue;
    }
    // Leave default or namespace imports untouched.
    if (clause.name || !clause.namedBindings || !ts.isNamedImports(clause.namedBindings)) continue;

    /** @type {Map<string, string[]>} */
    const byTarget = new Map();
    let unmapped = false;
    for (const el of clause.namedBindings.elements) {
      if (el.isTypeOnly) continue;
      const importedName = el.propertyName ? el.propertyName.text : el.name.text;
      const localName = el.name.text;
      const target = exportMap.get(importedName);
      if (!target) {
        options.warn?.(
          `[satchel-split-backend-barrel] Unmapped import "${importedName}" from "@/services/backend" in ${fileName}; keeping barrel import`,
        );
        unmapped = true;
        break;
      }
      const spec = importedName === localName ? localName : `${importedName} as ${localName}`;
      const list = byTarget.get(target) ?? [];
      list.push(spec);
      byTarget.set(target, list);
    }
    if (unmapped) continue;

    const start = stmt.getStart(sf);
    const end = stmt.getEnd();
    const originalNewlines = code.slice(start, end).match(/\n/g)?.length ?? 0;
    const baseReplacement = byTarget.size === 0
      ? ''
      : [...byTarget.entries()]
        .map(([target, specs]) => `import { ${specs.join(', ')} } from '${target}';`)
        .join(' ');
    const replacement = baseReplacement + '\n'.repeat(originalNewlines);
    edits.push({ start, end, text: replacement });
  }

  if (edits.length === 0) return null;

  let out = code;
  for (let i = edits.length - 1; i >= 0; i -= 1) {
    const edit = edits[i];
    if (!edit) continue;
    out = out.slice(0, edit.start) + edit.text + out.slice(edit.end);
  }
  return out;
}

/**
 * Rewrites `import { a, b } from '@/services/backend'` into direct submodule
 * imports during production builds so Rolldown can place each domain module
 * exclusively in the chunks that actually use it, while Vitest keeps importing
 * `@/services/backend` so `vi.mock('@/services/backend', ...)` continues to work.
 *
 * @returns {import('vite').Plugin}
 */
export function splitBackendBarrel() {
  /** @type {Map<string, string> | null} */
  let exportMap = null;
  let enabled = false;

  return {
    name: 'satchel-split-backend-barrel',
    configResolved(config) {
      enabled = config.command === 'build';
      if (enabled) exportMap = buildExportMap();
    },
    transform(code, id) {
      if (!enabled || !exportMap) return null;
      const normalized = id.split('?')[0]?.replace(/\\/g, '/') ?? '';
      if (!normalized.startsWith(SRC_ROOT_POSIX)) return null;
      if (!/\.(?:[cm]?[jt]sx?|vue)$/.test(normalized)) return null;
      if (id.includes('type=style') || id.includes('type=template')) return null;

      const next = rewriteBackendBarrelImports(code, exportMap, {
        fileName: normalized,
        warn: (msg) => this.warn(msg),
      });
      return next === null ? null : { code: next, map: null };
    },
  };
}
