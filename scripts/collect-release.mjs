// @ts-check
import { createHash } from 'node:crypto';
import { copyFileSync, existsSync, mkdirSync, readdirSync, readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { PLATFORMS } from './release-model.mjs';

const target = /** @type {keyof typeof PLATFORMS} */ (process.argv[2]);
const platform = PLATFORMS[target];
if (!platform) throw new Error('Unknown release target');
const plan = JSON.parse(readFileSync('output/release-plan.json', 'utf8'));
const root = join('target', target, 'release', 'bundle');
const out = join('output', 'release-artifacts', target);
mkdirSync(out, { recursive: true });
/**
 * Files directly in one Tauri bundle folder. Subfolders hold tools and AppDirs
 * (tauri-cli 2.13 put linuxdeploy AppImages in appimage/tools).
 * @param {string} folder @param {string} suffix @returns {string[]}
 */
function bundleFiles(folder, suffix) {
  const path = join(root, folder);
  if (!existsSync(path)) return [];
  return readdirSync(path, { withFileTypes: true })
    .filter(entry => entry.isFile() && entry.name.endsWith(suffix))
    .map(entry => join(path, entry.name));
}
const updater = bundleFiles(platform.updaterDir, platform.updater).filter(file => existsSync(file + '.sig'));
if (updater.length !== 1) throw new Error(`Expected one signed ${platform.updater} updater in ${platform.updaterDir} for ${target}, found ${updater.length}`);
const prefix = `Satchel-${platform.name}`;
const updaterName = prefix + platform.updater;
const signature = readFileSync(updater[0] + '.sig', 'utf8').trim();
if (!signature) throw new Error('Missing updater signature');
copyFileSync(updater[0], join(out, updaterName));
copyFileSync(updater[0] + '.sig', join(out, updaterName + '.sig'));
if (platform.installer && platform.installerDir) {
  const installer = bundleFiles(platform.installerDir, platform.installer);
  if (installer.length !== 1) throw new Error(`Expected one ${platform.installer} installer in ${platform.installerDir}, found ${installer.length}`);
  copyFileSync(installer[0], join(out, prefix + platform.installer));
}
const checksums = readdirSync(out).map(name => `${createHash('sha256').update(readFileSync(join(out, name))).digest('hex')}  ${name}`).join('\n') + '\n';
writeFileSync(join(out, prefix + '-SHA256SUMS'), checksums);
writeFileSync(join(out, platform.platform + '.json'), JSON.stringify({ ...plan, platform: platform.platform, name: updaterName, signature }, null, 2) + '\n');
