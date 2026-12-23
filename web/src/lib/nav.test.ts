import { afterEach, describe, expect, it } from 'vitest';
import { i18n } from './i18n/i18n.svelte.ts';
import { isActive, isItemActive, NAV, NAV_GROUPS, SETTINGS_NAV, translateNav, translateNavGroups } from './nav.ts';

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
	it('leaves the catalog out: it is reached from "New service"', () => {
		expect(NAV.map((item) => item.href)).not.toContain('/catalog');
	});
});

describe('NAV_GROUPS', () => {
	it('puts every page in one section, with an icon', () => {
		const hrefs = NAV.map((item) => item.href);
		expect(new Set(hrefs).size).toBe(hrefs.length);
		expect(hrefs).toEqual(['/', '/fleet', '/projects', '/deployments', '/metrics', '/shedding', '/alerts', '/settings']);
		expect(NAV.every((item) => item.icon)).toBe(true);
		expect(NAV_GROUPS.map((g) => g.items.length)).toEqual([2, 2, 3, 1]);
	});

	it('keeps Projects current on the catalog it leads to', () => {
		const projects = NAV.find((item) => item.href === '/projects')!;
		expect(isItemActive(projects, '/catalog')).toBe(true);
		expect(isItemActive(projects, '/catalog/redis')).toBe(true);
		expect(isItemActive(projects, '/builds/b1')).toBe(true);
		expect(isItemActive(projects, '/deployments')).toBe(false);
	});

	it('labels the sections in the current language', () => {
		i18n.locale = 'es';
		const groups = translateNavGroups(NAV_GROUPS);
		expect(groups.map((g) => g.label)).toEqual(['General', 'Cargas de trabajo', 'Operaciones', 'Configuración']);
		expect(groups[0].id).toBe('nav-groupOverview');
		i18n.locale = 'en';
	});
});

describe('SETTINGS_NAV', () => {
	it('links every settings page once', () => {
		const hrefs = SETTINGS_NAV.map((item) => item.href);
		expect(hrefs).toContain('/settings/registries');
		expect(hrefs).toContain('/settings/git-sources');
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
