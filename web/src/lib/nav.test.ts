import { describe, expect, it } from 'vitest';
import { isActive, SETTINGS_NAV } from './nav.ts';

describe('isActive', () => {
	it('matches sections by prefix and the root exactly', () => {
		expect(isActive('/', '/')).toBe(true);
		expect(isActive('/', '/alerts')).toBe(false);
		expect(isActive('/alerts', '/alerts')).toBe(true);
		expect(isActive('/projects', '/projects/shop/services/api')).toBe(true);
		expect(isActive('/projects', '/projectsx')).toBe(false);
	});
});

describe('SETTINGS_NAV', () => {
	it('links every settings page once', () => {
		const hrefs = SETTINGS_NAV.map((item) => item.href);
		expect(hrefs).toContain('/settings/registries');
		expect(new Set(hrefs).size).toBe(hrefs.length);
	});
});
