import { render } from 'svelte/server';
import { describe, expect, it } from 'vitest';
import type { NodeInfo } from '../../api/types.ts';
import { DAY } from '../../nodes.ts';
import FleetTable from './FleetTable.svelte';

const now = 100 * DAY;

function node(overrides: Partial<NodeInfo> = {}): NodeInfo {
	return {
		id: 'n1',
		name: 'edge-1',
		tags: ['prod'],
		status: 'online',
		local: false,
		agent_version: '0.3.1',
		last_seen_at: now,
		cert_fingerprint: 'ab',
		cert_not_after: now + 2 * DAY,
		created_at: 0,
		connected: true,
		heartbeat: null,
		...overrides
	};
}

describe('FleetTable', () => {
	it('shows status, usage, version and certificate expiry of each node', () => {
		const { body } = render(FleetTable, {
			props: {
				nodes: [
					node(),
					node({ id: 'n0', name: 'main', local: true, tags: [], cert_not_after: null, cert_fingerprint: null })
				],
				usage: { 'edge-1': { at: now, cpu: 12, memory: 91.4, disk: 50, diskMount: '/' } },
				now
			}
		});
		expect(body).toContain('href="/fleet/edge-1"');
		expect(body).toContain('prod');
		expect(body).toContain('0.3.1');
		expect(body).toContain('12%');
		expect(body).toContain('91%');
		expect(body).toContain('expires in 2d');
		expect(body).toContain('local');
		expect(body).toContain('not needed');
	});

	it('renders the empty state', () => {
		const { body } = render(FleetTable, { props: { nodes: [], usage: {}, now } });
		expect(body).toContain('No node is registered yet');
	});
});
