// Navigation of the app shell.

export interface NavItem {
	href: string;
	label: string;
}

export const NAV: readonly NavItem[] = [
	{ href: '/', label: 'Overview' },
	{ href: '/projects', label: 'Projects' },
	{ href: '/deployments', label: 'Deployments' }
];

/** Whether `href` is the current section for `pathname`. */
export function isActive(href: string, pathname: string): boolean {
	if (href === '/') return pathname === '/';
	return pathname === href || pathname.startsWith(`${href}/`);
}
