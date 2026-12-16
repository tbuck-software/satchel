import type { Plugin } from 'vite';

export function collectValueExports(sourceText: string, fileName: string): string[];
export function buildExportMap(): Map<string, string>;
export function rewriteBackendBarrelImports(
  code: string,
  exportMap: Map<string, string>,
  options?: { fileName?: string; warn?: (message: string) => void },
): string | null;
export function splitBackendBarrel(): Plugin;
