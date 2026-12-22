import { expect, test } from 'bun:test';
import { mkdtemp, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { archiveDigest, treeDigest, type TreeEntry } from './tree-digest';

// The cross-implementation vector: these archives' trees as the build service's tree patcher makes them (its
// patches are tree-vector.*.treepatch, which update::tree's tests digest to the same values).
const VECTOR = `${import.meta.dir}/../../app/tern/tests/fixtures/update/tree-vector`;
const TAR_DIGEST = 'ab1d0b3e6dc0006090d00ee1711a824e47fa6e9ec93aea0eb6cc8a4645d8ef68';
const ZIP_DIGEST = '2f156bd6f63df4cddefb09e9e744e6e08d124fb61b4a4c189e3a223baa672de8';

test('archives digest to the vector the client checks patches against', async () => {
   expect(await archiveDigest(`${VECTOR}.tar.gz`)).toBe(TAR_DIGEST);
   expect(await archiveDigest(`${VECTOR}.zip`)).toBe(ZIP_DIGEST);
});

test('the publisher gets the raw digest even with stdout discarded', async () => {
   const dir = await mkdtemp(join(tmpdir(), 'tern-tree-'));
   try {
      for (const [suffix, expected] of [['tar.gz', TAR_DIGEST], ['zip', ZIP_DIGEST]] as const) {
         const output = join(dir, `tree-vector.${suffix}`);
         const child = Bun.spawn(
            [process.execPath, `${import.meta.dir}/tree-digest.ts`, '--output', output, `${VECTOR}.${suffix}`],
            { stdout: 'ignore' }
         );
         expect(await child.exited).toBe(0);
         expect(await Bun.file(output).text()).toBe(expected);
      }
   } finally {
      await rm(dir, { recursive: true, force: true });
   }
});

test('the digest ignores entry order and covers every field', () => {
   const entries: TreeEntry[] = [
      { type: 'dir', path: 'tern', mode: 0o755 },
      { type: 'file', path: 'tern/tern', mode: 0o755, size: 3, sha256: 'a'.repeat(64) },
      { type: 'symlink', path: 'tern/link', target: 'tern' },
   ];
   const digest = treeDigest(entries);
   expect(treeDigest([...entries].reverse())).toBe(digest);
   const changed: TreeEntry[][] = [
      [{ type: 'dir', path: 'tern', mode: 0o700 }, entries[1]!, entries[2]!],
      [entries[0]!, { type: 'file', path: 'tern/tern', mode: 0o644, size: 3, sha256: 'a'.repeat(64) }, entries[2]!],
      [entries[0]!, { type: 'file', path: 'tern/tern', mode: 0o755, size: 4, sha256: 'a'.repeat(64) }, entries[2]!],
      [entries[0]!, { type: 'file', path: 'tern/tern', mode: 0o755, size: 3, sha256: 'b'.repeat(64) }, entries[2]!],
      [entries[0]!, entries[1]!, { type: 'symlink', path: 'tern/link', target: 'tern2' }],
      [entries[0]!, entries[1]!, { type: 'symlink', path: 'tern/link2', target: 'tern' }],
      [entries[0]!, entries[1]!],
   ];
   for (const tree of changed) expect(treeDigest(tree)).not.toBe(digest);
});
