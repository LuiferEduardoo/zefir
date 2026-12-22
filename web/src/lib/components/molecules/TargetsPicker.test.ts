import { render } from 'svelte/server';
import { describe, expect, it } from 'vitest';
import TargetsPicker from './TargetsPicker.svelte';

describe('TargetsPicker', () => {
	it('offers every node of the service, collapsed until something narrows the rollout', () => {
		const idle = render(TargetsPicker, { props: { nodes: ['edge-1', 'edge-2'], selected: [], tags: '' } }).body;
		expect(idle).toContain('every node of the service');
		expect(idle).toContain('edge-2');
		expect(idle).not.toMatch(/<details[^>]*open/);
		const narrowed = render(TargetsPicker, {
			props: { nodes: ['edge-1', 'edge-2'], selected: ['edge-1'], tags: '', error: 'bad tag' }
		}).body;
		expect(narrowed).toContain('narrowed');
		expect(narrowed).toMatch(/<details[^>]*open/);
		expect(narrowed).toContain('bad tag');
	});
});
