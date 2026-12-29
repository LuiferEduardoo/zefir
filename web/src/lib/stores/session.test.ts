import { describe, expect, it } from 'vitest';
import { loginUrl, safeNext, session } from './session.svelte.ts';

describe('safeNext', () => {
	it('keeps same-origin paths', () => {
		expect(safeNext('/projects/shop?x=1')).toBe('/projects/shop?x=1');
	});

	it('rejects external, protocol-relative and auth destinations', () => {
		for (const next of [null, '', 'https://evil.example', '//evil.example', '/\\evil.example', '/login', '/setup?x']) {
			expect(safeNext(next)).toBe('/');
		}
	});
});

describe('loginUrl', () => {
	it('remembers where the user was going', () => {
		expect(loginUrl(new URL('http://h/alerts?open=true'))).toBe('/login?next=%2Falerts%3Fopen%3Dtrue');
		expect(loginUrl(new URL('http://h/'))).toBe('/login');
	});
});

describe('session.can', () => {
	it("follows the principal's scopes, and allows nothing when signed out", () => {
		expect(session.can('read')).toBe(false);
		session.set({ kind: 'user', user: null, token: null, scopes: ['deploy'], expires_at: null });
		expect([session.can('read'), session.can('deploy'), session.can('admin')]).toEqual([true, true, false]);
		session.clear();
		expect(session.can('read')).toBe(false);
	});
});
