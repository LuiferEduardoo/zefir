import { describe, expect, it } from 'vitest';
import type { NodeInfo } from './api/types.ts';
import { applyLiveness, lastSeen, nodeLabel, nodeTone } from './nodes.ts';

function node(overrides: Partial<NodeInfo> = {}): NodeInfo {
	return {
		id: 'n1',
		name: 'edge-1',
		tags: [],
		status: 'online',
		local: false,
		agent_version: '0.1.0',
		last_seen_at: 1_000,
		cert_fingerprint: null,
		cert_not_after: null,
		created_at: 0,
		connected: true,
		heartbeat: null,
		...overrides
	};
}

describe('nodeTone', () => {
	it('follows the session, then the heartbeats', () => {
		expect(nodeTone(node())).toBe('success');
		expect(nodeTone(node({ heartbeat: { status: 'lost', last_seen: 5 } }))).toBe('warning');
		expect(nodeTone(node({ status: 'offline', connected: false }))).toBe('danger');
		expect(nodeTone(node({ status: 'pending', connected: false }))).toBe('neutral');
		expect(nodeTone(node({ status: 'revoked', connected: false }))).toBe('neutral');
	});
});

describe('nodeLabel and lastSeen', () => {
	it('mention lost heartbeats and prefer the latest heartbeat', () => {
		expect(nodeLabel(node())).toBe('online');
		const lost = node({ heartbeat: { status: 'lost', last_seen: 5_000 } });
		expect(nodeLabel(lost)).toBe('online, heartbeats lost');
		expect(lastSeen(lost)).toBe(5_000);
		expect(lastSeen(node())).toBe(1_000);
		expect(lastSeen(node({ last_seen_at: null }))).toBeNull();
	});
});

describe('applyLiveness', () => {
	it('updates the named node only', () => {
		const nodes = [node(), node({ id: 'n2', name: 'edge-2' })];
		const next = applyLiveness(nodes, { node: 'edge-2', status: 'lost', at: 9 });
		expect(next[0]).toEqual(nodes[0]);
		expect(next[1].heartbeat).toEqual({ status: 'lost', last_seen: 9 });
		expect(applyLiveness(nodes, { node: 'ghost', status: 'online', at: 1 })).toEqual(nodes);
	});
});
