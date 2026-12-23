import { render } from 'svelte/server';
import { describe, expect, it } from 'vitest';
import HealthTable from './HealthTable.svelte';

describe('HealthTable', () => {
	it('links each service to its page', () => {
		const { body } = render(HealthTable, {
			props: {
				health: [{ service: { id: 's1', project: 'imported', name: 'aceso-app' }, state: 'healthy' }]
			}
		});
		expect(body).toContain('href="/projects/imported/services/aceso-app"');
		expect(body).not.toContain('/projects/projects/');
	});
});
