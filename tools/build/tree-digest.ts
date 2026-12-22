#!/usr/bin/env bun
/**
 * The tree digest of a Tern archive: the `tree <sha256> <target>` line of a build's signed manifest
 * (tools/build/upload.sh), which installed Terns compare against a tree patch's entry list before using it
 * (app/tern/src/update/tree.rs, `digest`). Both sides must agree byte for byte; the test vector
 * app/tern/tests/fixtures/update/tree-vector.* is checked by both (tree-digest.test.ts and tree.rs's tests).
 *
 * The tree is what the build service's tree patcher (the platform repo's apps/build/treepatch.go) makes of the
 * archive, so the patch it sends lists exactly these entries:
 *
 * - `.zip` members from the central directory, `.tar.gz` members in order (PAX and GNU long names, a
 *   global header skipped); a member's path loses one trailing `/` and any leading `./` (with the `/`s after
 *   it), the archive root is skipped, and a path that is longer than 4 KiB, absolute, holds `\` or an empty,
 *   `.` or `..` component fails;
 * - modes are permission bits (`& 0o777`): a zip member's from its Unix attributes when made on Unix or macOS,
 *   from its MS-DOS attributes (folder `0o777`, else `0o666`, less `0o222` when read-only) when made on FAT,
 *   NTFS or VFAT, else 0; a trailing `/` makes a folder. A tar member's mode field;
 * - folders the archive only implies get `0o755`; a later member for the same folder sets its mode, a second
 *   one changes nothing; any other repeated path, a path under a non-folder, hard links and other member types
 *   fail;
 * - symlink targets are 1 to 4096 bytes, files' contents are hashed.
 *
 * The digest is SHA-256 of `stencil.tree.v1\n` followed by every entry in byte order of its path, each a
 * sequence of NUL-terminated fields: `dir`, path, mode; `file`, path, mode, size, sha256; or `symlink`, path,
 * target. Modes are octal and sizes decimal, without leading zeros; paths and targets are UTF-8 and hold no NUL.
 *
 * ```sh
 * bun tools/build/tree-digest.ts ARCHIVE...   # prints `<digest>  <archive>` per archive
 * bun tools/build/tree-digest.ts --output FILE ARCHIVE   # writes just the digest for upload.sh
 * ```
 */
import { createHash } from 'node:crypto';
import { gunzipSync, inflateRawSync } from 'node:zlib';

/** One entry of an archive's tree. */
export type TreeEntry =
   | { type: 'dir'; path: string; mode: number }
   | { type: 'file'; path: string; mode: number; size: number; sha256: string }
   | { type: 'symlink'; path: string; target: string };

const MAX_PATH = 4 << 10;
const MAX_TARGET = 4 << 10;
const IMPLIED_DIR_MODE = 0o755;
const utf8 = new TextDecoder('utf-8', { fatal: true });

/** The digest of `entries` (any order). */
export function treeDigest(entries: readonly TreeEntry[]): string {
   const hash = createHash('sha256').update('stencil.tree.v1\n');
   const sorted = entries
      .map(entry => ({ entry, key: Buffer.from(entry.path, 'utf-8') }))
      .sort((a, b) => Buffer.compare(a.key, b.key));
   for (const { entry } of sorted) {
      const fields =
         entry.type === 'dir'
            ? ['dir', entry.path, entry.mode.toString(8)]
            : entry.type === 'file'
              ? ['file', entry.path, entry.mode.toString(8), String(entry.size), entry.sha256]
              : ['symlink', entry.path, entry.target];
      for (const field of fields) {
         if (field.includes('\0')) throw new Error(`${entry.path}: a NUL in the tree`);
         hash.update(field, 'utf-8').update('\0');
      }
   }
   return hash.digest('hex');
}

/** The tree path of archive member `name`, or `undefined` for the archive root. */
function cleanPath(name: string): string | undefined {
   let path = name.endsWith('/') ? name.slice(0, -1) : name;
   while (path.startsWith('./')) path = path.slice(2).replace(/^\/+/, '');
   if (path === '' || path === '.') return undefined;
   if (Buffer.byteLength(path, 'utf-8') > MAX_PATH) throw new Error(`member path of ${path.length} bytes`);
   if (path.startsWith('/') || path.includes('\\')) throw new Error(`member ${JSON.stringify(name)}: unsafe path`);
   for (const part of path.split('/')) {
      if (part === '' || part === '.' || part === '..') throw new Error(`member ${JSON.stringify(name)}: unsafe path`);
   }
   return path;
}

/** A tree being built in archive order, as the tree patcher builds it. */
class Tree {
   readonly entries: TreeEntry[] = [];
   readonly #at = new Map<string, number>();
   readonly #implied = new Set<string>();

   add(entry: TreeEntry): void {
      for (let i = 0; i < entry.path.length; i++) {
         if (entry.path[i] !== '/') continue;
         const parent = entry.path.slice(0, i);
         const at = this.#at.get(parent);
         if (at !== undefined) {
            if (this.entries[at]!.type !== 'dir') throw new Error(`${entry.path}: ${parent} is not a folder`);
            continue;
         }
         this.#push({ type: 'dir', path: parent, mode: IMPLIED_DIR_MODE });
         this.#implied.add(parent);
      }
      const at = this.#at.get(entry.path);
      if (at === undefined) {
         this.#push(entry);
         return;
      }
      const existing = this.entries[at]!;
      if (existing.type !== 'dir' || entry.type !== 'dir') throw new Error(`member ${entry.path} appears twice`);
      if (this.#implied.delete(entry.path)) existing.mode = entry.mode;
   }

   #push(entry: TreeEntry): void {
      this.#at.set(entry.path, this.entries.length);
      this.entries.push(entry);
   }
}

function symlinkTarget(path: string, bytes: Uint8Array): string {
   if (bytes.length === 0 || bytes.length > MAX_TARGET) throw new Error(`${path}: symlink target of ${bytes.length} bytes`);
   return utf8.decode(bytes);
}

/** The tree of a `.zip` archive. */
export function zipTree(zip: Buffer): TreeEntry[] {
   const tree = new Tree();
   let eocd = -1;
   for (let i = zip.length - 22; i >= Math.max(0, zip.length - 22 - 0xffff); i--) {
      if (zip.readUInt32LE(i) === 0x06054b50) {
         eocd = i;
         break;
      }
   }
   if (eocd < 0) throw new Error('not a zip archive');
   let count = zip.readUInt16LE(eocd + 10);
   let offset = zip.readUInt32LE(eocd + 16);
   if (count === 0xffff || offset === 0xffffffff) {
      const locator = eocd - 20;
      if (locator < 0 || zip.readUInt32LE(locator) !== 0x07064b50) throw new Error('zip64 archive without its locator');
      const end = Number(zip.readBigUInt64LE(locator + 8));
      if (zip.readUInt32LE(end) !== 0x06064b50) throw new Error('bad zip64 end of central directory');
      count = Number(zip.readBigUInt64LE(end + 32));
      offset = Number(zip.readBigUInt64LE(end + 48));
   }
   for (let n = 0; n < count; n++) {
      if (zip.readUInt32LE(offset) !== 0x02014b50) throw new Error('bad central directory entry');
      const madeBy = zip.readUInt16LE(offset + 4) >> 8;
      const method = zip.readUInt16LE(offset + 10);
      const crc = zip.readUInt32LE(offset + 16);
      let compressed = zip.readUInt32LE(offset + 20);
      let size = zip.readUInt32LE(offset + 24);
      const nameLen = zip.readUInt16LE(offset + 28);
      const extraLen = zip.readUInt16LE(offset + 30);
      const commentLen = zip.readUInt16LE(offset + 32);
      const attrs = zip.readUInt32LE(offset + 38);
      let local = zip.readUInt32LE(offset + 42);
      const name = utf8.decode(zip.subarray(offset + 46, offset + 46 + nameLen));
      const extra = zip.subarray(offset + 46 + nameLen, offset + 46 + nameLen + extraLen);
      for (let at = 0; at + 4 <= extra.length; ) {
         const id = extra.readUInt16LE(at);
         const len = extra.readUInt16LE(at + 2);
         if (id === 0x0001) {
            let field = at + 4;
            const next = () => {
               const value = Number(extra.readBigUInt64LE(field));
               field += 8;
               return value;
            };
            if (size === 0xffffffff) size = next();
            if (compressed === 0xffffffff) compressed = next();
            if (local === 0xffffffff) local = next();
         }
         at += 4 + len;
      }
      offset += 46 + nameLen + extraLen + commentLen;

      // Go's archive/zip FileHeader.Mode.
      let type: 'dir' | 'symlink' | 'file' | 'other' = 'file';
      let perm = 0;
      if (madeBy === 3 || madeBy === 19) {
         const unix = attrs >>> 16;
         perm = unix & 0o777;
         const format = unix & 0o170000;
         if (format === 0o040000) type = 'dir';
         else if (format === 0o120000) type = 'symlink';
         else if (format !== 0o100000 && format !== 0) type = 'other';
      } else if (madeBy === 0 || madeBy === 11 || madeBy === 14) {
         if (attrs & 0x10) {
            type = 'dir';
            perm = 0o777;
         } else {
            perm = 0o666;
         }
         if (attrs & 0x01) perm &= ~0o222;
      }
      if (name.endsWith('/')) type = 'dir';

      const path = cleanPath(name);
      if (path === undefined) {
         if (type === 'dir') continue;
         throw new Error(`member ${JSON.stringify(name)}: unsafe path`);
      }
      if (type === 'dir') {
         tree.add({ type: 'dir', path, mode: perm });
         continue;
      }
      if (type === 'other') throw new Error(`member ${JSON.stringify(name)}: unsupported type`);
      if (zip.readUInt32LE(local) !== 0x04034b50) throw new Error(`member ${name}: bad local header`);
      const start = local + 30 + zip.readUInt16LE(local + 26) + zip.readUInt16LE(local + 28);
      const raw = zip.subarray(start, start + compressed);
      if (method !== 0 && method !== 8) throw new Error(`member ${name}: compression method ${method}`);
      const contents = method === 0 ? raw : inflateRawSync(raw);
      if (contents.length !== size || (Bun.hash.crc32(contents) >>> 0) !== crc) {
         throw new Error(`member ${name}: checksum mismatch`);
      }
      if (type === 'symlink') tree.add({ type: 'symlink', path, target: symlinkTarget(path, contents) });
      else {
         const sha256 = createHash('sha256').update(contents).digest('hex');
         tree.add({ type: 'file', path, mode: perm, size: contents.length, sha256 });
      }
   }
   return tree.entries;
}

/** A NUL-terminated header field. */
function field(block: Buffer, start: number, length: number): Buffer {
   const bytes = block.subarray(start, start + length);
   const nul = bytes.indexOf(0);
   return nul < 0 ? bytes : bytes.subarray(0, nul);
}

/** A tar header number: octal, or base-256 with the high bit set. */
function numeric(block: Buffer, start: number, length: number): number {
   const bytes = block.subarray(start, start + length);
   if (bytes[0]! & 0x80) {
      let value = BigInt(bytes[0]! & 0x7f);
      for (const byte of bytes.subarray(1)) value = (value << 8n) | BigInt(byte);
      return Number(value);
   }
   const text = bytes.toString('latin1').replace(/\0.*$/s, '').trim();
   return text === '' ? 0 : Number.parseInt(text, 8);
}

/** The tree of a `.tar.gz` archive. */
export function tarTree(gzipped: Buffer): TreeEntry[] {
   const tar = gunzipSync(gzipped);
   const tree = new Tree();
   let pax: Map<string, string> = new Map();
   let longName: string | undefined;
   let longLink: string | undefined;
   for (let at = 0; at + 512 <= tar.length; ) {
      const block = tar.subarray(at, at + 512);
      if (block.every(byte => byte === 0)) break;
      let sum = 0;
      for (let i = 0; i < 512; i++) sum += i >= 148 && i < 156 ? 0x20 : block[i]!;
      if (sum !== numeric(block, 148, 8)) throw new Error('tar header checksum mismatch');
      const flag = String.fromCharCode(block[156]!);
      let size = numeric(block, 124, 12);
      if (pax.has('size')) size = Number(pax.get('size'));
      const data = tar.subarray(at + 512, at + 512 + size);
      at += 512 + Math.ceil(size / 512) * 512;
      if (flag === 'x') {
         pax = parsePax(data);
         continue;
      }
      if (flag === 'g') {
         pax = new Map();
         continue;
      }
      if (flag === 'L') {
         longName = utf8.decode(field(data, 0, data.length));
         continue;
      }
      if (flag === 'K') {
         longLink = utf8.decode(field(data, 0, data.length));
         continue;
      }
      const ustar = block.subarray(257, 263).toString('latin1') === 'ustar\0';
      const prefix = ustar ? utf8.decode(field(block, 345, 155)) : '';
      const short = utf8.decode(field(block, 0, 100));
      const name = pax.get('path') ?? longName ?? (prefix ? `${prefix}/${short}` : short);
      const link = pax.get('linkpath') ?? longLink ?? utf8.decode(field(block, 157, 100));
      [pax, longName, longLink] = [new Map(), undefined, undefined];
      // Go's archive/tar: an old regular file whose name ends in `/` is a folder.
      const type = flag === '\0' ? (name.endsWith('/') ? '5' : '0') : flag;
      const path = cleanPath(name);
      if (path === undefined) {
         if (type === '5') continue;
         throw new Error(`member ${JSON.stringify(name)}: unsafe path`);
      }
      const perm = numeric(block, 100, 8) & 0o777;
      if (type === '5') tree.add({ type: 'dir', path, mode: perm });
      else if (type === '2') tree.add({ type: 'symlink', path, target: symlinkTarget(path, Buffer.from(link, 'utf-8')) });
      else if (type === '0') {
         const sha256 = createHash('sha256').update(data).digest('hex');
         tree.add({ type: 'file', path, mode: perm, size: data.length, sha256 });
      }
      else throw new Error(`member ${JSON.stringify(name)}: unsupported tar type ${JSON.stringify(flag)}`);
   }
   return tree.entries;
}

/** PAX extended header records (`<length> <key>=<value>\n`). */
function parsePax(data: Buffer): Map<string, string> {
   const records = new Map<string, string>();
   for (let at = 0; at < data.length; ) {
      const space = data.indexOf(0x20, at);
      const length = Number.parseInt(data.subarray(at, space).toString('latin1'), 10);
      if (space < 0 || !(length > 0)) throw new Error('bad PAX record');
      const record = utf8.decode(data.subarray(space + 1, at + length - 1));
      const eq = record.indexOf('=');
      records.set(record.slice(0, eq), record.slice(eq + 1));
      at += length;
   }
   return records;
}

/** The tree digest of the archive at `path`, picked by name as the tree patcher picks it. */
export async function archiveDigest(path: string): Promise<string> {
   const bytes = Buffer.from(await Bun.file(path).arrayBuffer());
   if (path.endsWith('.zip')) return treeDigest(zipTree(bytes));
   if (path.endsWith('.tar.gz') || path.endsWith('.tgz')) return treeDigest(tarTree(bytes));
   throw new Error(`${path}: not a .zip or .tar.gz archive`);
}

if (import.meta.main) {
   const paths = process.argv.slice(2);
   if (paths.length === 0 || (paths[0] === '--output' && paths.length !== 3)) {
      console.error('usage: tree-digest.ts ARCHIVE... | --output FILE ARCHIVE');
      process.exit(2);
   }
   if (paths[0] === '--output') {
      await Bun.write(paths[1]!, await archiveDigest(paths[2]!));
   } else {
      for (const path of paths) console.log(`${await archiveDigest(path)}  ${path}`);
   }
}
