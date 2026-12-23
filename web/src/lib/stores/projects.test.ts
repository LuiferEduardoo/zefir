import { describe, expect, it } from 'vitest';
import type { Project } from '../api/types.ts';
import { projectNames } from './projects.svelte.ts';

const project = (name: string, display_name: string | null = null): Project => ({
	id: name,
	name,
	display_name,
	internal_network: false,
	created_at: 0
});

describe('projectNames', () => {
	it('labels projects by display name, falling back to the slug', () => {
		projectNames.setAll([project('shop', 'Online Shop'), project('blog')]);
		expect(projectNames.label('shop')).toBe('Online Shop');
		expect(projectNames.label('blog')).toBe('blog');
		expect(projectNames.label('unknown')).toBe('unknown');
		expect(projectNames.displayName('blog')).toBeUndefined();
	});

	it('remembers renames and cleared names', () => {
		projectNames.setAll([project('shop', 'Online Shop')]);
		projectNames.remember(project('shop', 'Tienda'));
		expect(projectNames.label('shop')).toBe('Tienda');
		projectNames.remember(project('shop', null));
		expect(projectNames.label('shop')).toBe('shop');
	});

	it('keeps the known names when loading fails', async () => {
		projectNames.setAll([project('shop', 'Online Shop')]);
		await projectNames.load(() => Promise.reject(new Error('offline')));
		expect(projectNames.label('shop')).toBe('Online Shop');
		await projectNames.load(() => Promise.resolve([project('blog', 'Blog')]));
		expect(projectNames.label('shop')).toBe('shop');
		expect(projectNames.label('blog')).toBe('Blog');
	});
});
