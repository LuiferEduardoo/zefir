import { render } from 'svelte/server';
import { describe, expect, it } from 'vitest';
import type { Service } from '../../api/types.ts';
import ServiceSummary from './ServiceSummary.svelte';

const service: Service = {
	id: 's1',
	project_id: 'p1',
	name: 'api',
	image: 'img:1',
	tier: 'normal',
	port: 8080,
	env: [],
	secrets: [],
	probe: null,
	stop_grace_secs: 20,
	migrate_cmd: null,
	volumes: [],
	domains: [],
	placement: 'tags:prod',
	desired_state: 'running',
	shed: false,
	created_at: 0,
	updated_at: 0,
	instances: [
		{ node: 'edge-1', state: 'running', health: 'healthy' },
		{ node: 'edge-2', state: 'offline', health: null }
	]
};

describe('ServiceSummary', () => {
	it('shows the placement and each node instance', () => {
		const { body } = render(ServiceSummary, { props: { service, health: null } });
		expect(body).toContain('nodes tagged prod');
		expect(body).toContain('href="/fleet/edge-1"');
		expect(body).toContain('healthy');
		expect(body).toContain('offline');
	});

	it('names the default node without instances', () => {
		const { body } = render(ServiceSummary, {
			props: { service: { ...service, placement: null, instances: undefined }, health: null }
		});
		expect(body).toContain('default node');
		expect(body).not.toContain('/fleet/');
	});
});
