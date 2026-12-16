import { describe, expect, it, vi } from 'vitest';
import { buildExportMap, rewriteBackendBarrelImports } from './vite-backend-barrel.mjs';

describe('vite-backend-barrel AST transform', () => {
  const exportMap = new Map([
    ['backendListAccounts', '@/services/backend/startupReads'],
    ['backendListThreads', '@/services/backend/startupReads'],
    ['backendTrashThreads', '@/services/backend/threads'],
    ['backendSendMessage', '@/services/backend/composer'],
  ]);

  it('splits runtime imports into direct submodules while preserving line count', () => {
    const input = [
      "import {",
      "  backendListAccounts,",
      "  backendTrashThreads as trash,",
      "  type BackendThread,",
      "} from '@/services/backend';",
      "const x = 1;",
    ].join('\n');

    const out = rewriteBackendBarrelImports(input, exportMap);
    expect(out).not.toBeNull();
    expect(out).toContain("import { backendListAccounts } from '@/services/backend/startupReads';");
    expect(out).toContain("import { backendTrashThreads as trash } from '@/services/backend/threads';");
    expect(out).not.toContain('BackendThread');
    expect(out.split('\n').length).toBe(input.split('\n').length);
  });

  it('ignores commented-out imports and string literals', () => {
    const input = [
      "// import { backendListAccounts, backendTrashThreads } from '@/services/backend';",
      "/* import { backendSendMessage } from '@/services/backend'; */",
      "const sample = \"import { backendListAccounts } from '@/services/backend';\";",
    ].join('\n');

    const out = rewriteBackendBarrelImports(input, exportMap);
    expect(out).toBeNull();
  });

  it('erases pure type-only barrel imports', () => {
    const input = "import type { BackendThread } from '@/services/backend';\nexport const ok = true;\n";
    const out = rewriteBackendBarrelImports(input, exportMap);
    expect(out).toBe('\nexport const ok = true;\n');
  });

  it('warns and preserves the barrel import when an imported value is unmapped', () => {
    const warn = vi.fn();
    const input = "import { backendListAccounts, unknownHelper } from '@/services/backend';\n";
    const out = rewriteBackendBarrelImports(input, exportMap, { fileName: 'src/test.ts', warn });
    expect(out).toBeNull();
    expect(warn).toHaveBeenCalledWith(expect.stringContaining('unknownHelper'));
  });

  it('maps real repository exports from src/services/backend/index.ts with startupReads precedence', () => {
    const realMap = buildExportMap();
    expect(realMap.get('backendListAccounts')).toBe('@/services/backend/startupReads');
    expect(realMap.get('backendListTopics')).toBe('@/services/backend/startupReads');
    expect(realMap.get('backendTrashThreads')).toBe('@/services/backend/threads');
  });
});
