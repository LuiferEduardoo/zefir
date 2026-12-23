import { render } from 'svelte/server';
import { describe, expect, it } from 'vitest';
import DeploymentTimeline from './DeploymentTimeline.svelte';

describe('DeploymentTimeline', () => {
	it('shows a failed step output as a monospace block', () => {
		const { body } = render(DeploymentTimeline, {
			props: {
				events: [
					{ status: 'migrating', message: 'running migrations', at: 1, output: null },
					{
						status: 'rolling_back',
						message: 'migration command exited with code 1',
						output: 'connecting to ***\nError: <relation> missing',
						at: 2
					},
					{ status: 'failed', message: 'rolled back', at: 3 }
				]
			}
		});
		expect(body).toContain('Last lines of the container output');
		expect(body.match(/<pre/g)).toHaveLength(1);
		expect(body).toContain('connecting to ***\nError: &lt;relation> missing');
	});
});
