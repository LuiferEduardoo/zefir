import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

async function load() {
	vi.resetModules();
	return (await import('./sidebar.svelte.ts')).sidebar;
}

describe('sidebar', () => {
	const saved = new Map<string, string>();

	beforeEach(() => {
		saved.clear();
		vi.stubGlobal('localStorage', {
			getItem: (key: string) => saved.get(key) ?? null,
			setItem: (key: string, value: string) => void saved.set(key, value),
			removeItem: (key: string) => void saved.delete(key)
		});
	});
	afterEach(() => vi.unstubAllGlobals());

	it('starts expanded and remembers being collapsed', async () => {
		const sidebar = await load();
		expect(sidebar.collapsed).toBe(false);
		sidebar.toggle();
		expect(sidebar.collapsed).toBe(true);
		expect((await load()).collapsed).toBe(true);
	});

	it('forgets the preference when expanded again', async () => {
		saved.set('zefir.sidebar', 'collapsed');
		const sidebar = await load();
		sidebar.toggle();
		expect(sidebar.collapsed).toBe(false);
		expect(saved.size).toBe(0);
	});

	it('still toggles without storage', async () => {
		const fail = () => {
			throw new Error('denied');
		};
		vi.stubGlobal('localStorage', { getItem: fail, setItem: fail, removeItem: fail });
		const sidebar = await load();
		sidebar.toggle();
		expect(sidebar.collapsed).toBe(true);
	});
});
