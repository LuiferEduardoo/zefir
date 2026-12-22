import { render } from 'svelte/server';
import { describe, expect, it } from 'vitest';
import type { Deployment, Rollout } from '../../api/types.ts';
import RolloutPanel from './RolloutPanel.svelte';

const deployment = (id: string, node: string, status: Deployment['status'], error: string | null = null): Deployment => ({
	id,
	service_id: 's1',
	release_id: 'r1',
	status,
	trigger: 'manual',
	started_at: 0,
	finished_at: 1,
	error,
	node,
	rollout_id: 'ro1'
});

const rollout: Rollout = {
	id: 'ro1',
	status: 'partial',
	service: { id: 's1', project: 'shop', name: 'api' },
	release_id: 'r1',
	image: 'img:2',
	trigger: 'manual',
	started_at: 0,
	finished_at: 1,
	deployments: [deployment('dep-1', 'edge-1', 'succeeded'), deployment('dep-2', 'edge-2', 'failed', 'node offline')]
};

describe('RolloutPanel', () => {
	it('shows the aggregate status and every node, linking the other deployments', () => {
		const { body } = render(RolloutPanel, { props: { rollout, current: 'dep-1' } });
		expect(body).toContain('Partial');
		expect(body).toContain('1 of 2 nodes succeeded, 1 failed');
		expect(body).toContain('href="/fleet/edge-2"');
		expect(body).toContain('href="/deployments/dep-2?project=shop&amp;service=api"');
		expect(body).not.toContain('href="/deployments/dep-1');
		expect(body).toContain('(this one)');
		expect(body).toContain('node offline');
	});
});
