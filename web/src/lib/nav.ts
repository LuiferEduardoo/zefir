// Navigation of the app shell. Labels are message keys, translated with
// `translateNav` where the menu is rendered (so they follow the language).

import { t, type MessageKey } from './i18n/i18n.svelte.ts';

export interface NavItem {
	href: string;
	label: string;
}

export interface NavEntry {
	href: string;
	key: MessageKey;
}

export const NAV: readonly NavEntry[] = [
	{ href: '/', key: 'nav.overview' },
	{ href: '/fleet', key: 'nav.fleet' },
	{ href: '/projects', key: 'nav.projects' },
	{ href: '/catalog', key: 'nav.catalog' },
	{ href: '/deployments', key: 'nav.deployments' },
	{ href: '/metrics', key: 'nav.metrics' },
	{ href: '/shedding', key: 'nav.shedding' },
	{ href: '/alerts', key: 'nav.alerts' },
	{ href: '/settings', key: 'nav.settings' }
];

export const SETTINGS_NAV: readonly NavEntry[] = [
	{ href: '/settings', key: 'nav.account' },
	{ href: '/settings/users', key: 'nav.users' },
	{ href: '/settings/tokens', key: 'nav.tokens' },
	{ href: '/settings/registries', key: 'nav.registries' },
	{ href: '/settings/updates', key: 'nav.updates' },
	{ href: '/settings/audit', key: 'nav.audit' }
];

/** The entries with their labels in the current language. */
export function translateNav(entries: readonly NavEntry[]): NavItem[] {
	return entries.map(({ href, key }) => ({ href, label: t(key) }));
}

/** Whether `href` is the current section for `pathname`. */
export function isActive(href: string, pathname: string): boolean {
	if (href === '/') return pathname === '/';
	return pathname === href || pathname.startsWith(`${href}/`);
}
