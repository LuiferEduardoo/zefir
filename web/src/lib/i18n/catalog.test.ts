import { describe, expect, it } from 'vitest';
import { AREAS, CATALOGS, en, es } from './catalog.ts';
import { LOCALES } from './types.ts';

const placeholders = (text: string) => [...text.matchAll(/\{(\w+)\}/g)].map((m) => m[1]).sort();

describe('message catalogs', () => {
	it('have exactly the same keys in every language', () => {
		const keys = Object.keys(en).sort();
		for (const locale of LOCALES) {
			const other = Object.keys(CATALOGS[locale]).sort();
			expect(other.filter((k) => !keys.includes(k)), `extra keys in ${locale}`).toEqual([]);
			expect(keys.filter((k) => !other.includes(k)), `missing keys in ${locale}`).toEqual([]);
		}
	});

	it('have the same keys in every area module, and no key in two areas', () => {
		const seen = new Map<string, string>();
		for (const [area, mod] of Object.entries(AREAS)) {
			expect(Object.keys(mod.es).sort(), area).toEqual(Object.keys(mod.en).sort());
			for (const key of Object.keys(mod.en)) {
				expect(seen.get(key), `${key} is in ${seen.get(key)} and ${area}`).toBeUndefined();
				seen.set(key, area);
			}
		}
	});

	it('translate every message with the same placeholders, never empty', () => {
		for (const key of Object.keys(en) as (keyof typeof en)[]) {
			expect(es[key].trim(), key).not.toBe('');
			expect(placeholders(es[key]), key).toEqual(placeholders(en[key]));
		}
	});

	it('give every plural message both forms', () => {
		for (const key of Object.keys(en)) {
			if (key.endsWith('.one')) expect(Object.keys(en), key).toContain(key.replace(/\.one$/, '.other'));
		}
	});
});
