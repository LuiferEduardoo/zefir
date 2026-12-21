import { render } from 'svelte/server';
import { describe, expect, it } from 'vitest';
import AuditTable from './AuditTable.svelte';

describe('AuditTable', () => {
	it('renders actors, actions and details', () => {
		const { body } = render(AuditTable, {
			props: {
				entries: [
					{
						id: 42,
						at: 0,
						actor: { kind: 'user', id: 'u1', name: 'admin' },
						action: 'service.update',
						target: '/api/v1/projects/shop/services/api',
						ip: '203.0.113.7',
						status: 200,
						details: { reason: 'x' }
					}
				]
			}
		});
		expect(body).toContain('admin');
		expect(body).toContain('service.update');
		expect(body).toContain('203.0.113.7');
		expect(body).toContain('reason');
	});
});
