#!/usr/bin/env bun
/**
 * Reads and sets the version of Tern's SDK packages, which is Tern's own:
 * tools/build/release.sh writes a `v<version>` release's version into them in
 * the release commit, and .github/workflows/tern-sdk.yml publishes them at it
 * once that release ships.
 *
 *   bun tools/build/sdk-version.ts               # the version every SDK manifest carries
 *   bun tools/build/sdk-version.ts set VERSION   # write VERSION into the manifests and their lockfiles
 *   bun tools/build/sdk-version.ts files         # the files `set` rewrites, one per line
 *
 * Reading fails when the manifests disagree. The Go module has no manifest
 * version: its `sdk/go/tern/v<version>` tag is its version.
 */
import { resolve } from 'node:path';
import { $ } from 'bun';
import { VERSION } from './release-tags';

const root = resolve(import.meta.dir, '../..');

/** Each SDK manifest and its one version line, capturing the version. */
const MANIFESTS: readonly (readonly [path: string, line: RegExp])[] = [
   ['sdk/rust/Cargo.toml', /^version = "(.*)"$/dgm],
   ['sdk/python/pyproject.toml', /^version = "(.*)"$/dgm],
   ['sdk/typescript/package.json', /^\s*"version": "(.*)",$/dgm],
];

/** The lockfiles recording the manifests' versions, each with the command that rewrites it after them. */
const LOCKFILES: readonly (readonly [path: string, refresh: () => Promise<unknown>])[] = [
   ['Cargo.lock', () => $`cargo update --workspace --quiet`.cwd(root)],
   ['sdk/python/uv.lock', () => $`uv lock --quiet`.cwd(resolve(root, 'sdk/python'))],
   ['bun.lock', () => $`bun install --lockfile-only --silent`.cwd(root)],
];

function fail(message: string): never {
   console.error(`sdk-version: ${message}`);
   process.exit(1);
}

/** The manifest at `path`, and where `line` finds its version in it. */
async function load(path: string, line: RegExp): Promise<{ text: string; start: number; end: number }> {
   const text = await Bun.file(resolve(root, path)).text();
   const matches = [...text.matchAll(line)];
   const span = matches.length === 1 ? matches[0]?.indices?.[1] : undefined;
   if (!span) fail(`${path} has ${matches.length} version lines, not one`);
   const [start, end] = span;
   return { text, start, end };
}

const [command, ...args] = process.argv.slice(2);

if (command === undefined) {
   const found = await Promise.all(
      MANIFESTS.map(async ([path, line]): Promise<[path: string, version: string]> => {
         const { text, start, end } = await load(path, line);
         return [path, text.slice(start, end)];
      })
   );
   const versions = new Set(found.map(([, version]) => version));
   if (versions.size !== 1) {
      fail(`the SDK manifests disagree: ${found.map(([path, version]) => `${path} ${version}`).join(', ')}`);
   }
   console.log(...versions);
} else if (command === 'set' && args.length === 1) {
   const [version = ''] = args;
   if (!VERSION.test(version)) fail(`${version} is not a version (MAJOR.MINOR.PATCH[-PRE][+BUILD])`);
   for (const [path, line] of MANIFESTS) {
      const { text, start, end } = await load(path, line);
      await Bun.write(resolve(root, path), text.slice(0, start) + version + text.slice(end));
   }
   for (const [, refresh] of LOCKFILES) await refresh();
} else if (command === 'files' && args.length === 0) {
   for (const [path] of [...MANIFESTS, ...LOCKFILES]) console.log(path);
} else {
   console.error(
      'usage: bun tools/build/sdk-version.ts\n' +
         '       bun tools/build/sdk-version.ts set VERSION\n' +
         '       bun tools/build/sdk-version.ts files'
   );
   process.exit(2);
}
