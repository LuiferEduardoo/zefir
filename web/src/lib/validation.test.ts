import { afterEach, describe, expect, it } from 'vitest';
import { i18n } from './i18n/i18n.svelte.ts';
import {
	validateDisplayName,
	validateEnvKey,
	validatePassword,
	validateSlug,
	validateUsername
} from './validation.ts';

describe('validation', () => {
	it('checks usernames', () => {
		expect(validateUsername('admin.ops-1_x')).toBeNull();
		expect(validateUsername('')).not.toBeNull();
		expect(validateUsername('bad name')).not.toBeNull();
		expect(validateUsername('a'.repeat(65))).not.toBeNull();
	});

	it('checks password length', () => {
		expect(validatePassword('x'.repeat(12))).toBeNull();
		expect(validatePassword('x'.repeat(11))).not.toBeNull();
		expect(validatePassword('x'.repeat(1025))).not.toBeNull();
	});
});

describe('validateSlug', () => {
	it('accepts dns-friendly slugs', () => {
		expect(validateSlug('shop')).toBeNull();
		expect(validateSlug('api-2')).toBeNull();
	});

	it('rejects the rest', () => {
		for (const bad of ['', 'Shop', '2api', 'api-', 'a--b', 'a_b', 'x'.repeat(21)]) {
			expect(validateSlug(bad)).not.toBeNull();
		}
	});
});

describe('validateEnvKey', () => {
	it('follows the server rule', () => {
		expect(validateEnvKey('DATABASE_URL')).toBeNull();
		expect(validateEnvKey('_x1')).toBeNull();
		expect(validateEnvKey('1X')).not.toBeNull();
		expect(validateEnvKey('A-B')).not.toBeNull();
		expect(validateEnvKey('A'.repeat(129))).not.toBeNull();
	});
});

describe('validateDisplayName', () => {
	it('accepts empty (cleared) and unicode names up to 64 characters', () => {
		expect(validateDisplayName('')).toBeNull();
		expect(validateDisplayName('  Tienda en línea  ')).toBeNull();
		expect(validateDisplayName('ñ'.repeat(64))).toBeNull();
	});

	it('rejects long names and control characters', () => {
		expect(validateDisplayName('x'.repeat(65))).not.toBeNull();
		expect(validateDisplayName('a\nb')).not.toBeNull();
		expect(validateDisplayName('a\u001bb')).not.toBeNull();
	});
});

describe('validation messages', () => {
	afterEach(() => {
		i18n.locale = 'en';
	});

	it('follow the current language', () => {
		expect(validatePassword('short')).toBe('Use at least 12 characters.');
		expect(validateSlug('')).toBe('The name is required.');
		i18n.locale = 'es';
		expect(validatePassword('short')).toBe('Se requieren al menos 12 caracteres.');
		expect(validateSlug('')).toBe('El nombre es obligatorio.');
		expect(validateUsername('')).toBe('El nombre de usuario es obligatorio.');
	});
});
