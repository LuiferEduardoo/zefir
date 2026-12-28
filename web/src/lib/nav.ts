// Navigation of the app shell. Labels are message keys, translated with
// `translateNav`/`translateNavGroups` where the menu is rendered (so they
// follow the language).

import type { Scope } from './api/types.ts';
import type { IconName } from './components/atoms/icons.ts';
import { t, type MessageKey } from './i18n/i18n.svelte.ts';

export interface NavItem {
	href: string;
	label: string;
	icon?: IconName;
	/** Other path prefixes that make the item current (pages reached from it). */
	also?: readonly string[];
}

export interface NavEntry {
	href: string;
	key: MessageKey;
	icon?: IconName;
	also?: readonly string[];
	/** What opening the page needs; `read` (everyone) without it. */
	scope?: Scope;
}

export interface NavGroupEntry {
	key: MessageKey;
	items: readonly NavEntry[];
}

export interface NavGroup {
	/** Stable id, for `aria-labelledby`. */
	id: string;
	label: string;
	items: NavItem[];
}

/** The sidebar: sections of the existing pages, in order. */
export const NAV_GROUPS: readonly NavGroupEntry[] = [
	{
		key: 'nav.groupOverview',
		items: [
			{ href: '/', key: 'nav.overview', icon: 'home' },
			{ href: '/fleet', key: 'nav.fleet', icon: 'server' }
		]
	},
	{
		key: 'nav.groupWorkloads',
		items: [
			// The catalog has no entry: it is reached from "New service"; the
			// Compose import, from the list of projects.
			{ href: '/projects', key: 'nav.projects', icon: 'folder', also: ['/catalog', '/compose', '/builds'] },
			{ href: '/deployments', key: 'nav.deployments', icon: 'rocket' }
		]
	},
	{
		key: 'nav.groupOperations',
		items: [
			{ href: '/metrics', key: 'nav.metrics', icon: 'chart' },
			{ href: '/backups', key: 'nav.backups', icon: 'archive' },
			{ href: '/shedding', key: 'nav.shedding', icon: 'gauge' },
			{ href: '/alerts', key: 'nav.alerts', icon: 'bell' }
		]
	},
	{
		key: 'nav.groupSettings',
		items: [{ href: '/settings', key: 'nav.settings', icon: 'settings' }]
	}
];

/** Every sidebar entry, in order. */
export const NAV: readonly NavEntry[] = NAV_GROUPS.flatMap((group) => group.items);

export const SETTINGS_NAV: readonly NavEntry[] = [
	{ href: '/settings', key: 'nav.account' },
	{ href: '/settings/users', key: 'nav.users', scope: 'admin' },
	{ href: '/settings/tokens', key: 'nav.tokens', scope: 'admin' },
	{ href: '/settings/registries', key: 'nav.registries', scope: 'admin' },
	{ href: '/settings/git-sources', key: 'nav.gitSources', scope: 'admin' },
	{ href: '/settings/backup-destinations', key: 'nav.backupDestinations', scope: 'admin' },
	{ href: '/settings/updates', key: 'nav.updates' },
	{ href: '/settings/audit', key: 'nav.audit', scope: 'admin' }
];

/** The scope a page needs to be opened: its entry's; the catalog and the Compose import create projects. */
export function requiredScope(pathname: string): Scope {
	if (isActive('/catalog', pathname) || isActive('/compose', pathname)) return 'admin';
	const matches = SETTINGS_NAV.filter((entry) => isActive(entry.href, pathname));
	return matches.find((entry) => entry.scope)?.scope ?? 'read';
}

/** The entries of the pages that `can` allows opening. */
export function visibleNav(entries: readonly NavEntry[], can: (scope: Scope) => boolean): NavEntry[] {
	return entries.filter((entry) => can(entry.scope ?? 'read'));
}

/** The entries with their labels in the current language. */
export function translateNav(entries: readonly NavEntry[]): NavItem[] {
	return entries.map(({ key, scope: _, ...rest }) => ({ ...rest, label: t(key) }));
}

/** The sidebar sections with their labels in the current language. */
export function translateNavGroups(groups: readonly NavGroupEntry[]): NavGroup[] {
	return groups.map((group) => ({
		id: group.key.replace('.', '-'),
		label: t(group.key),
		items: translateNav(group.items)
	}));
}

/** Whether `href` is the current section for `pathname`. */
export function isActive(href: string, pathname: string): boolean {
	if (href === '/') return pathname === '/';
	return pathname === href || pathname.startsWith(`${href}/`);
}

/** Whether a sidebar item is current: its own section or one reached from it. */
export function isItemActive(item: Pick<NavItem, 'href' | 'also'>, pathname: string): boolean {
	return isActive(item.href, pathname) || (item.also ?? []).some((prefix) => isActive(prefix, pathname));
}
