import { describe, expect, it } from 'vitest';
import { loginUrl, safeNext } from './session.svelte.ts';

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
