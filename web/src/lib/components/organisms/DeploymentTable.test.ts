import { render } from 'svelte/server';
import { afterEach, describe, expect, it } from 'vitest';
import type { Deployment } from '../../api/types.ts';
import { i18n } from '../../i18n/i18n.svelte.ts';
import DeploymentTable from './DeploymentTable.svelte';

afterEach(() => {
	i18n.locale = 'en';
});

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

describe('DeploymentTable in Spanish', () => {
	it('translates the headers, the status, the trigger and the default empty state', () => {
		i18n.locale = 'es';
		const { body } = render(DeploymentTable, { props: { deployments: [deployment] } });
		expect(body).toContain('>Despliegue<');
		expect(body).toContain('>Estado<');
		expect(body).toContain('Fallido');
		expect(body).toContain('>webhook<');
		expect(render(DeploymentTable, { props: { deployments: [] } }).body).toContain('Aún no hay despliegues.');
	});
});
