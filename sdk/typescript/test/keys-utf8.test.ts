import { describe, expect, test } from 'bun:test';
import { KeyDecoder, type Key } from '../src/keys.js';

function decodeWhole(bytes: number[]): Key[] {
   const d = new KeyDecoder();
   return [...d.feed(Uint8Array.from(bytes)), ...d.flush()];
}

describe('KeyDecoder UTF-8 validation', () => {
   test('drops lone continuation, overlong and out-of-range bytes without emitting keys', () => {
      for (const bytes of [
         [0x80],
         [0xbf],
         [0xc0, 0xaf],
         [0xc1, 0xbf],
         [0xf5, 0x80, 0x80, 0x80],
         [0xff],
         [0xed, 0xa0, 0x80],
         [0xe0, 0x80, 0x80],
         [0x1b, 0x80],
      ]) {
         expect(decodeWhole(bytes)).toEqual([]);
      }
   });

   test('invalid lead bytes do not swallow valid keys that follow them', () => {
      expect(decodeWhole([0xe0, 0x7a, 0x71]).map(k => k.name)).toEqual(['z', 'q']);
      expect(decodeWhole([0xf0, 0x61, 0x62, 0x63]).map(k => k.name)).toEqual(['a', 'b', 'c']);
      expect(decodeWhole([0xe2, 0x28, 0xa1]).map(k => k.name)).toEqual(['(']);
   });

   test('truncated multi-byte sequences drop cleanly on flush or invalid continuation', () => {
      expect(decodeWhole([0xe2, 0x82])).toEqual([]);
      expect(decodeWhole([0xf0, 0x9f, 0x98])).toEqual([]);

      const d = new KeyDecoder();
      expect(d.feed(Uint8Array.from([0xe2, 0x82]))).toEqual([]);
      const after = d.feed(Uint8Array.from([0x7a]));
      expect(after.map(k => k.name)).toEqual(['z']);
      expect(after[0]?.text).toBe('z');
      expect(d.flush()).toEqual([]);
   });

   test('non-ASCII bytes that fail continuation checks as they arrive do not wait', () => {
      const d = new KeyDecoder();
      expect(d.feed(Uint8Array.from([0xe0]))).toEqual([]);
      expect(d.feed(Uint8Array.from([0x7a])).map(k => k.name)).toEqual(['z']);
      expect(d.pending).toBe(false);
   });

   test('valid multi-byte characters still decode across every split', () => {
      const bytes = [0x1b, 0xc3, 0xa9]; // Alt+é
      const whole = decodeWhole(bytes);
      expect(whole).toHaveLength(1);
      expect(whole[0]).toMatchObject({ name: 'é', alt: true });

      const euro = [0xe2, 0x82, 0xac];
      for (let split = 1; split < euro.length; split++) {
         const d = new KeyDecoder();
         const got = [
            ...d.feed(Uint8Array.from(euro.slice(0, split))),
            ...d.feed(Uint8Array.from(euro.slice(split))),
         ];
         expect(got).toEqual([expect.objectContaining({ name: '€', text: '€' })]);
      }
      expect(decodeWhole([0xf0, 0x9f, 0x98, 0x80])[0]).toMatchObject({ name: '😀', text: '😀' });
   });
});
