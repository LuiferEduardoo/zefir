// Navigation of the app shell.

export interface NavItem {
	href: string;
	label: string;
}

export const NAV: readonly NavItem[] = [
	{ href: '/', label: 'Overview' },
	{ href: '/fleet', label: 'Fleet' },
	{ href: '/projects', label: 'Projects' },
	{ href: '/deployments', label: 'Deployments' },
	{ href: '/metrics', label: 'Metrics' },
	{ href: '/shedding', label: 'Shedding' },
	{ href: '/alerts', label: 'Alerts' },
	{ href: '/settings', label: 'Settings' }
];

export const SETTINGS_NAV: readonly NavItem[] = [
	{ href: '/settings', label: 'Account' },
	{ href: '/settings/users', label: 'Users' },
	{ href: '/settings/tokens', label: 'API tokens' },
	{ href: '/settings/registries', label: 'Registries' },
	{ href: '/settings/audit', label: 'Audit log' }
];

/** Whether `href` is the current section for `pathname`. */
export function isActive(href: string, pathname: string): boolean {
	if (href === '/') return pathname === '/';
	return pathname === href || pathname.startsWith(`${href}/`);
}
