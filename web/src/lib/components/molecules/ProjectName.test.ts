import { render } from 'svelte/server';
import { describe, expect, it } from 'vitest';
import ProjectName from '../atoms/ProjectName.svelte';
import { projectNames } from '../../stores/projects.svelte.ts';
import ServiceRefLink from './ServiceRefLink.svelte';

describe('ProjectName', () => {
	it('shows the display name with the slug muted', () => {
		const { body } = render(ProjectName, { props: { name: 'shop', displayName: 'Online Shop' } });
		expect(body).toContain('Online Shop');
		expect(body).toMatch(/class="slug[^"]*"[^>]*>shop</);
	});

	it('shows only the slug without a display name', () => {
		const { body } = render(ProjectName, { props: { name: 'shop', displayName: null } });
		expect(body).toContain('shop');
		expect(body).not.toContain('slug');
	});
});

describe('ServiceRefLink', () => {
	it('links by slug and labels by display name', () => {
		projectNames.setAll([
			{ id: 'p1', name: 'shop', display_name: 'Online Shop', internal_network: false, created_at: 0 }
		]);
		const { body } = render(ServiceRefLink, { props: { project: 'shop', name: 'api' } });
		expect(body).toContain('href="/projects/shop/services/api"');
		expect(body).toContain('Online Shop/api');
		expect(body).toContain('shop/api');
		projectNames.setAll([]);
	});
});
