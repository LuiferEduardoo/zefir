import { afterEach, describe, expect, it, vi } from 'vitest';
import { detectLocale, has, i18n, interpolate, matchLocale, t, tv } from './i18n.svelte.ts';

afterEach(() => {
	i18n.locale = 'en';
	vi.unstubAllGlobals();
});

describe('i18n', () => {
	it('matches language tags to supported locales', () => {
		expect(matchLocale('es-AR')).toBe('es');
		expect(matchLocale('ES')).toBe('es');
		expect(matchLocale('en_GB')).toBe('en');
		expect(matchLocale('fr-FR')).toBeNull();
		expect(matchLocale(null)).toBeNull();
	});

	it('prefers the saved choice, then the browser languages, then English', () => {
		const storage = new Map<string, string>();
		vi.stubGlobal('localStorage', {
			getItem: (k: string) => storage.get(k) ?? null,
			setItem: (k: string, v: string) => storage.set(k, v)
		});
		vi.stubGlobal('navigator', { languages: ['fr-FR', 'es-MX'], language: 'fr-FR' });
		expect(detectLocale()).toBe('es');
		storage.set('zefir.locale', 'en');
		expect(detectLocale()).toBe('en');
		storage.set('zefir.locale', 'klingon');
		vi.stubGlobal('navigator', { languages: ['fr-FR'], language: 'fr-FR' });
		expect(detectLocale()).toBe('en');
	});

	it('falls back to English when storage throws', () => {
		vi.stubGlobal('localStorage', {
			getItem: () => {
				throw new Error('denied');
			}
		});
		vi.stubGlobal('navigator', undefined);
		expect(detectLocale()).toBe('en');
	});

	it('switches language, remembers it and sets <html lang>', () => {
		const storage = new Map<string, string>();
		vi.stubGlobal('localStorage', {
			getItem: (k: string) => storage.get(k) ?? null,
			setItem: (k: string, v: string) => storage.set(k, v)
		});
		const root = { lang: 'en' };
		vi.stubGlobal('document', { documentElement: root });
		expect(t('common.save')).toBe('Save');
		i18n.set('es');
		expect(t('common.save')).toBe('Guardar');
		expect(storage.get('zefir.locale')).toBe('es');
		expect(root.lang).toBe('es');
		i18n.init();
		expect(i18n.locale).toBe('es');
	});

	it('keeps working when storage is unavailable', () => {
		vi.stubGlobal('localStorage', {
			setItem: () => {
				throw new Error('quota');
			}
		});
		expect(() => i18n.set('es')).not.toThrow();
		expect(i18n.locale).toBe('es');
	});

	it('fills placeholders and translates API values with a fallback', () => {
		expect(interpolate('Hello {name}, {missing}', { name: 'ops' })).toBe('Hello ops, {missing}');
		expect(has('common.save')).toBe(true);
		expect(has('common.nope')).toBe(false);
		expect(tv('common', 'save')).toBe('Save');
		expect(tv('status', 'warp_speed', (v) => v.toUpperCase())).toBe('WARP_SPEED');
	});
});
