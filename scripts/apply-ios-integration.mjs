#!/usr/bin/env node
import { execFileSync } from "node:child_process";
import {
  existsSync,
  readFileSync,
  readdirSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
import { dirname, join, relative, resolve } from "node:path";
import process from "node:process";

const root = resolve(process.cwd());
const apple = join(root, "src-tauri", "gen", "apple");
const projectPath = join(apple, "project.yml");
// The Swift side is a package that src-tauri/build.rs links into libapp.a:
// it imports `Tauri`, which only the Rust build has (see Package.swift).
const swiftPackageSources = join(root, "src-tauri", "ios", "Sources", "SatchelIOS");
const swiftSources = [
  "SatchelMobileIntegration.swift",
  "SatchelNotificationRouting.swift",
];
const expectedBundleId = "de.tbuck.satchel";
// The Share Extension. Its target name must not contain "_iOS": `tauri ios
// build` rewrites the bundle identifier of every configuration list that does.
const shareTarget = "satchel_ShareExtension";
const shareSources = join(root, "src-tauri", "ios", "ShareExtension");
const shareBundleId = `${expectedBundleId}.share`;
const appGroup = `group.${expectedBundleId}`;

/**
 * @param {string} message
 */
function fail(message) {
  throw new Error(`iOS integration: ${message}`);
}
/**
 * @param {string} path
 */
function readRequired(path) {
  if (!existsSync(path))
    fail(`missing ${relative(root, path)}; run tauri ios init --ci first`);
  return readFileSync(path, "utf8");
}
/**
 * @param {string} directory
 * @param {string | ((entry: string) => boolean)} filename
 * @returns {string[]}
 */
function filesBelow(directory, filename) {
  const matches =
    typeof filename === "string" ? (/** @type {string} */ entry) => entry === filename : filename;
  const found = [];
  for (const entry of readdirSync(directory)) {
    const path = join(directory, entry);
    const stat = statSync(path);
    if (stat.isDirectory()) found.push(...filesBelow(path, matches));
    else if (matches(entry)) found.push(path);
  }
  return found;
}
/** The custom URL schemes `plugins.deep-link` registers for mobile. */
function deepLinkSchemes() {
  /** @type {{ plugins?: { "deep-link"?: { mobile?: Array<{ scheme?: string | string[] }> } } }} */
  const config = JSON.parse(
    readRequired(join(root, "src-tauri", "tauri.conf.json")),
  );
  const schemes = (config.plugins?.["deep-link"]?.mobile ?? [])
    .flatMap((domain) => domain.scheme ?? [])
    .filter((scheme) => scheme !== "http" && scheme !== "https");
  if (schemes.length === 0)
    fail("tauri.conf.json registers no custom deep-link scheme");
  return [...new Set(schemes)];
}

/**
 * Declare the OAuth callback scheme where xcodegen will read it.
 *
 * xcodegen regenerates Info.plist from project.yml, so anything the deep-link
 * plugin writes into the plist directly is gone the next time the project is
 * generated — and without CFBundleURLTypes iOS never hands the callback back
 * to the app, leaving the OAuth flow to time out.
 */
/**
 * @param {string} text
 * @param {string[]} schemes
 */
function withUrlTypes(text, schemes) {
  if (text.includes("CFBundleURLTypes")) return text;
  const anchor = /\n( *)path: [^\n]*_iOS\/Info\.plist\n *properties:\n/;
  const match = text.match(anchor);
  if (!match) fail("no generated Info.plist properties block in project.yml");
  const indent = " ".repeat(match[1].length + 2);
  const block = [
    `${indent}CFBundleURLTypes:`,
    `${indent}  - CFBundleURLName: ${schemes[0]}`,
    `${indent}    CFBundleURLSchemes:`,
    ...schemes.map((scheme) => `${indent}      - ${scheme}`),
    "",
  ].join("\n");
  return text.replace(anchor, (found) => `${found}${block}`);
}

/** The team `tauri ios build` signs the app with; it does not set it on other targets. */
function developmentTeam() {
  /** @type {{ bundle?: { iOS?: { developmentTeam?: string } } }} */
  const config = JSON.parse(
    readRequired(join(root, "src-tauri", "tauri.conf.json")),
  );
  return process.env.APPLE_DEVELOPMENT_TEAM || config.bundle?.iOS?.developmentTeam;
}

/**
 * Add the Share Extension target, embed it in the app and put both into the
 * App Group they hand shares over through.
 * @param {string} text
 */
function withShareExtension(text) {
  const group = (/** @type {string} */ indent) =>
    `${indent}com.apple.security.application-groups:\n${indent}  - ${appGroup}\n`;
  const entitlements = /\n {6}path: satchel_iOS\/satchel_iOS\.entitlements\n( {6}properties:\n)?/;
  const found = text.match(entitlements);
  if (!found) fail("no app entitlements in project.yml");
  if (!text.includes(appGroup)) {
    text = text.replace(entitlements, (match, properties) =>
      `${match}${properties ? "" : "      properties:\n"}${group("        ")}`);
  }

  if (text.includes(`\n  ${shareTarget}:\n`)) return text;
  const version = text.match(/CFBundleShortVersionString: "?([^"\n]+)"?\n/)?.[1];
  if (!version) fail("no app version in project.yml");
  const library = /\n {6}- framework: libapp\.a\n {8}embed: false\n/;
  const targets = "\ntargets:\n";
  if (!library.test(text) || !text.includes(targets))
    fail("no app target to embed the Share Extension in");
  text = text.replace(library, (match) =>
    `${match}      - target: ${shareTarget}\n        embed: true\n`);

  const team = developmentTeam();
  // Counts are far past the per-share cap on purpose: above them iOS hides
  // Satchel from the sheet instead of letting it report what was left out.
  const block = `  ${shareTarget}:
    type: app-extension
    platform: iOS
    productName: SatchelShare
    sources:
      - path: ../../ios/ShareExtension
    info:
      path: ${shareTarget}/Info.plist
      properties:
        CFBundleDisplayName: Satchel
        CFBundlePackageType: XPC!
        CFBundleShortVersionString: "${version}"
        CFBundleVersion: "${version}"
        NSExtension:
          NSExtensionPointIdentifier: com.apple.share-services
          NSExtensionPrincipalClass: SatchelShareViewController
          NSExtensionAttributes:
            NSExtensionActivationRule:
              NSExtensionActivationSupportsText: true
              NSExtensionActivationSupportsWebURLWithMaxCount: 1000
              NSExtensionActivationSupportsImageWithMaxCount: 1000
              NSExtensionActivationSupportsMovieWithMaxCount: 1000
              NSExtensionActivationSupportsFileWithMaxCount: 1000
    entitlements:
      path: ${shareTarget}/${shareTarget}.entitlements
      properties:
${group("        ")}    settings:
      base:
        PRODUCT_NAME: SatchelShare
        PRODUCT_BUNDLE_IDENTIFIER: ${shareBundleId}
        APPLICATION_EXTENSION_API_ONLY: true
        SKIP_INSTALL: true
        SWIFT_VERSION: "5.0"
        TARGETED_DEVICE_FAMILY: "1,2"
${team ? `        DEVELOPMENT_TEAM: ${team}\n` : ""}`;
  return text.replace(targets, () => targets + block);
}

const schemes = deepLinkSchemes();
let project = readRequired(projectPath);
if (!project.includes(`PRODUCT_BUNDLE_IDENTIFIER: ${expectedBundleId}`)) {
  fail(`unexpected bundle identifier; expected ${expectedBundleId}`);
}
project = withUrlTypes(project, schemes);
for (const file of ["ShareViewController.swift", "ShareCollector.swift", "ShareStaging.swift"]) {
  readRequired(join(shareSources, file));
}
if (!readRequired(join(shareSources, "ShareStaging.swift")).includes(`"${appGroup}"`))
  fail(`ShareStaging.swift does not use the ${appGroup} App Group`);
project = withShareExtension(project);
writeFileSync(projectPath, project);

const mainFiles = filesBelow(join(apple, "Sources"), "main.mm");
if (mainFiles.length !== 1)
  fail(`expected one generated main.mm, found ${mainFiles.length}`);
const mainPath = mainFiles[0];
let main = readRequired(mainPath);
// Remove the pre-plugin installation injected by earlier versions. Plugin
// registration now owns installation, after NotificationManager.init.
main = main.replace('\nextern "C" void satchel_mobile_install(void);\n', "");
main = main.replace("\tsatchel_mobile_install();\n", "");
if (main.includes("satchel_mobile_install"))
  fail("unexpected legacy delegate installation");
// The Swift entry points live in libapp.a, and the linker loads an archive
// member only when something references it. Rust resolves them with dlsym, so
// this table is that reference; Mach-O's `used` attribute keeps it through dead
// stripping/LTO. It never calls the initializer: plugin setup still installs
// the delegate after the notification plugin.
const hooksStart = "// Satchel notification native hooks: begin";
const hooksEnd = "// Satchel notification native hooks: end";
if (main.includes(hooksStart) !== main.includes(hooksEnd)
    || main.split(hooksStart).length > 2 || main.split(hooksEnd).length > 2
    || (main.includes(hooksStart) && main.indexOf(hooksEnd) < main.indexOf(hooksStart)))
  fail("unexpected native hook retention block");
if (main.includes(hooksStart)) {
  const start = main.indexOf(hooksStart);
  const end = main.indexOf(hooksEnd) + hooksEnd.length;
  main = main.slice(0, start) + main.slice(end).replace(/^\n/, "");
}
const include = '#include "bindings/bindings.h"\n';
if (main.split(include).length !== 2)
  fail("unexpected generated main.mm bindings include");
const hooks = `${hooksStart}
#include <stdint.h>
extern "C" void *init_plugin_satchel_mail_notifications(void);
extern "C" uint32_t satchel_mobile_frontend_ready(uint32_t, bool);
extern "C" void satchel_mobile_response_handled(const char *);
__attribute__((used)) static const struct {
  void *(*initialize)(void);
  uint32_t (*lifecycle)(uint32_t, bool);
  void (*handled)(const char *);
} satchel_notification_native_hooks = {
  init_plugin_satchel_mail_notifications,
  satchel_mobile_frontend_ready,
  satchel_mobile_response_handled,
};
${hooksEnd}
`;
main = main.replace(include, include + hooks);
writeFileSync(mainPath, main);

// Earlier generations copied the Swift into the app target. A second copy there
// cannot import `Tauri` and would define the entry points twice.
for (const filename of swiftSources) {
  rmSync(join(dirname(mainPath), filename), { force: true });
}
for (const swift of filesBelow(join(apple, "Sources"), (entry) => entry.endsWith(".swift"))) {
  if (/^\s*import\s+Tauri\b/m.test(readFileSync(swift, "utf8")))
    fail(`${relative(root, swift)} imports Tauri, which the Xcode target cannot see`);
}

// The removed files must leave the generated project too; xcodegen rewrites it.
const xcodeProjects = readdirSync(apple).filter((entry) =>
  entry.endsWith(".xcodeproj"),
);
if (xcodeProjects.length > 1) {
  fail(
    `expected at most one generated Xcode project, found ${xcodeProjects.length}`,
  );
}
if (xcodeProjects.length === 1) {
  execFileSync(
    "xcodegen",
    ["generate", "--spec", projectPath, "--project", apple],
    { cwd: apple, stdio: "inherit" },
  );
}

for (const required of [
  "init_plugin_satchel_mail_notifications",
  "UNUserNotificationCenterDelegate",
  "satchel_mobile_frontend_ready",
  "satchel_mobile_response_handled",
]) {
  const all = swiftSources
    .map((name) => readRequired(join(swiftPackageSources, name)))
    .join("\n");
  if (!all.includes(required)) fail(`verification failed for ${required}`);
}
for (const required of [
  '.package(name: "Tauri", path: "../.tauri/tauri-api")',
  'name: "SatchelIOS"',
]) {
  if (!readRequired(join(root, "src-tauri", "ios", "Package.swift")).includes(required))
    fail(`Package.swift verification failed for ${required}`);
}

for (const scheme of schemes) {
  if (!project.includes(`- ${scheme}`))
    fail(`project.yml does not register the ${scheme} URL scheme`);
}
// Present once xcodegen has run; `tauri ios init` on its own leaves none.
const plistPath = join(apple, project.match(/path: ([^\n]*_iOS\/Info\.plist)/)[1]);
if (existsSync(plistPath)) {
  const plist = readFileSync(plistPath, "utf8");
  for (const key of ["CFBundleURLTypes", "CFBundleURLSchemes"]) {
    if (!plist.includes(key))
      fail(`generated Info.plist is missing ${key}; xcodegen did not pick it up`);
  }
}

console.log(`Applied Satchel iOS integration to ${relative(root, apple)}`);
