import { render } from 'svelte/server';
import { describe, expect, it } from 'vitest';
import type { Deployment } from '../../api/types.ts';
import DeploymentTable from './DeploymentTable.svelte';

const deployment: Deployment = {
	id: 'dep-123456789',
	service_id: 's1',
	release_id: 'r1',
	status: 'failed',
	trigger: 'webhook',
	started_at: 1000,
	finished_at: 5000,
	error: 'probe failed',
	image: 'ghcr.io/acme/api:2'
};

describe('DeploymentTable', () => {
	it('links to the detail page with the service and shows errors', () => {
		const { body } = render(DeploymentTable, {
			props: { deployments: [deployment], service: { project: 'shop', name: 'api' } }
		});
		expect(body).toContain('/deployments/dep-123456789?project=shop&amp;service=api');
		expect(body).toContain('probe failed');
		expect(body).toContain('Failed');
		expect(body).toContain('4s');
	});

	it('shows the node column when deployments name their node', () => {
		const withNode = render(DeploymentTable, {
			props: { deployments: [{ ...deployment, node: 'edge-1' }, { ...deployment, id: 'dep-2' }] }
		}).body;
		expect(withNode).toContain('>Node<');
		expect(withNode).toContain('href="/fleet/edge-1"');
		const without = render(DeploymentTable, { props: { deployments: [deployment] } }).body;
		expect(without).not.toContain('>Node<');
	});

	it('renders the empty state', () => {
		const { body } = render(DeploymentTable, { props: { deployments: [], empty: 'Nothing here.' } });
		expect(body).toContain('Nothing here.');
	});
});
