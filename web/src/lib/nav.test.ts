import { afterEach, describe, expect, it } from 'vitest';
import { i18n } from './i18n/i18n.svelte.ts';
import { isActive, NAV, SETTINGS_NAV, translateNav } from './nav.ts';

describe('isActive', () => {
	it('matches sections by prefix and the root exactly', () => {
		expect(isActive('/', '/')).toBe(true);
		expect(isActive('/', '/alerts')).toBe(false);
		expect(isActive('/alerts', '/alerts')).toBe(true);
		expect(isActive('/projects', '/projects/shop/services/api')).toBe(true);
		expect(isActive('/projects', '/projectsx')).toBe(false);
	});
});

describe('NAV', () => {
	it('links the service catalog next to the projects', () => {
		const hrefs = NAV.map((item) => item.href);
		expect(hrefs.indexOf('/catalog')).toBe(hrefs.indexOf('/projects') + 1);
		expect(isActive('/catalog', '/catalog/postgresql')).toBe(true);
	});
});

describe('SETTINGS_NAV', () => {
	it('links every settings page once', () => {
		const hrefs = SETTINGS_NAV.map((item) => item.href);
		expect(hrefs).toContain('/settings/registries');
		expect(new Set(hrefs).size).toBe(hrefs.length);
	});
});

describe('translateNav', () => {
	afterEach(() => {
		i18n.locale = 'en';
	});

	it('labels the menu in the current language', () => {
		expect(translateNav(NAV).map((i) => i.label)).toContain('Deployments');
		i18n.locale = 'es';
		expect(translateNav(NAV).map((i) => i.label)).toContain('Despliegues');
		expect(translateNav(SETTINGS_NAV)[0]).toEqual({ href: '/settings', label: 'Cuenta' });
	});
});
