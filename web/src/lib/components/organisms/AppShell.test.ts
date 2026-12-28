import { createRawSnippet } from 'svelte';
import { render } from 'svelte/server';
import { describe, expect, it } from 'vitest';
import { NAV_GROUPS, translateNavGroups } from '../../nav.ts';
import AppShell from './AppShell.svelte';

const children = createRawSnippet(() => ({ render: () => '<p>page</p>' }));
const noop = () => {};

function shell(pathname: string, extra: Record<string, unknown> = {}) {
	return render(AppShell, {
		props: {
			groups: translateNavGroups(NAV_GROUPS),
			pathname,
			username: 'admin',
			live: 'open',
			theme: 'system',
			onToggleCollapsed: noop,
			onToggleTheme: noop,
			onLogout: noop,
			children,
			...extra
		}
	}).body;
}

describe('AppShell', () => {
	it('groups the sidebar in labelled sections with an icon per item', () => {
		const body = shell('/');
		for (const section of ['Overview', 'Workloads', 'Operations', 'Settings'])
			expect(body).toContain(`>${section}</h2>`);
		expect(body).toContain('aria-labelledby="nav-nav-groupWorkloads"');
		expect(body.match(/class="icon/g)?.length).toBeGreaterThanOrEqual(8);
		expect(body).not.toContain('href="/catalog"');
	});

	it('marks the current section, and Projects on catalog pages', () => {
		expect(shell('/deployments/abc')).toMatch(/href="\/deployments" aria-current="page"/);
		expect(shell('/catalog/redis')).toMatch(/href="\/projects" aria-current="page"/);
		expect(shell('/catalog/redis').match(/aria-current="page"/g)).toHaveLength(1);
	});

	it('shows the version and an update badge linking to Settings → Updates', () => {
		const current = shell('/', { version: '0.2.1' });
		expect(current).toContain('href="/settings/updates"');
		expect(current).toContain('v0.2.1');
		expect(current).not.toContain('Update available');
		expect(shell('/', { version: '0.2.1', updateAvailable: true })).toContain('Update available');
		expect(shell('/')).not.toContain('href="/settings/updates"');
	});

	it('collapses to icons, keeping every label for assistive technology', () => {
		const expanded = shell('/');
		expect(expanded).toContain('aria-label="Collapse sidebar"');
		expect(expanded).not.toContain('title="Projects"');
		const collapsed = shell('/', { collapsed: true });
		expect(collapsed).toContain('aria-label="Expand sidebar"');
		expect(collapsed).toContain('title="Projects"');
		expect(collapsed).toMatch(/<span class="label[^"]*">Projects<\/span>/);
	});

	it('has a menu button for small screens', () => {
		expect(shell('/')).toMatch(/<button class="menu-toggle[^"]*" aria-expanded="false" aria-controls="sidebar"/);
	});
});
