/**
 * Records which Pinia stores each built chunk carries, for `bundle:check`: the
 * Vite manifest names chunks, not the modules inside them.
 */
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');

/** @returns {import('vite').Plugin} */
export function storeModules() {
  return {
    name: 'satchel-store-modules',
    apply: 'build',
    generateBundle(_options, bundle) {
      const chunks = Object.values(bundle).flatMap((output) => (output.type === 'chunk'
        ? [[output.fileName, output.moduleIds
          .map((id) => path.relative(root, id).split(path.sep).join('/'))
          .filter((id) => id.startsWith('src/stores/'))]]
        : []));
      this.emitFile({ type: 'asset', fileName: '.vite/store-modules.json', source: JSON.stringify(Object.fromEntries(chunks)) });
    },
  };
}
