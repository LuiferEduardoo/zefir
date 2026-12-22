import { describe, expect, it } from 'vitest';
import type { MetricSeries, NodeInfo } from './api/types.ts';
import {
	DAY,
	activeNodes,
	applyLiveness,
	certificateState,
	hostUsage,
	lastSeen,
	lastUsage,
	nodeLabel,
	nodeTone,
	parseSlugList,
	usageTone
} from './nodes.ts';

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

describe('certificateState', () => {
	const now = 1_000 * DAY;
	it('tells missing, expired, expiring and valid certificates apart', () => {
		expect(certificateState({ cert_not_after: null }, now)).toEqual({ tone: 'neutral', label: 'none' });
		expect(certificateState({ cert_not_after: now }, now)).toEqual({ tone: 'danger', label: 'expired' });
		expect(certificateState({ cert_not_after: now + DAY / 2 }, now)).toEqual({ tone: 'warning', label: 'expires today' });
		expect(certificateState({ cert_not_after: now + 3 * DAY + 5 }, now)).toEqual({
			tone: 'warning',
			label: 'expires in 3d'
		});
		expect(certificateState({ cert_not_after: now + 30 * DAY }, now)).toEqual({ tone: 'success', label: 'valid for 30d' });
	});
});

describe('host usage', () => {
	it('reads CPU, memory and the fullest disk', () => {
		expect(
			hostUsage(7, {
				cpu_percent: 12.5,
				memory_percent: 40,
				'disk_used_percent:/': 50,
				'disk_used_percent:/var/lib/docker': 81,
				load_1: 0.5
			})
		).toEqual({ at: 7, cpu: 12.5, memory: 40, disk: 81, diskMount: '/var/lib/docker' });
		expect(hostUsage(1, {})).toEqual({ at: 1, cpu: null, memory: null, disk: null, diskMount: null });
	});

	it('takes the last point of a series', () => {
		const value = (avg: number) => ({ avg, min: avg, max: avg, samples: 1 });
		expect(lastUsage({ subject: 'host', resolution: 'raw', points: [] })).toBeNull();
		expect(lastUsage(null)).toBeNull();
		const series: MetricSeries = {
			subject: 'host',
			resolution: 'raw',
			points: [
				{ at: 1, values: { cpu_percent: value(90) } },
				{ at: 2, values: { cpu_percent: value(10), memory_percent: value(20) } }
			]
		};
		expect(lastUsage(series)).toEqual({ at: 2, cpu: 10, memory: 20, disk: null, diskMount: null });
	});

	it('colours gauges by pressure', () => {
		expect(usageTone(null)).toBe('neutral');
		expect(usageTone(74.9)).toBe('success');
		expect(usageTone(75)).toBe('warning');
		expect(usageTone(95)).toBe('danger');
	});
});

describe('parseSlugList', () => {
	it('splits, deduplicates, sorts and validates', () => {
		expect(parseSlugList('')).toEqual({ values: [], error: null });
		expect(parseSlugList(' prod,arm64  prod ')).toEqual({ values: ['arm64', 'prod'], error: null });
		expect(parseSlugList('ok, Bad').error).toMatch(/^"Bad": /);
	});
});

describe('activeNodes', () => {
	it('leaves revoked nodes out', () => {
		expect(activeNodes([node(), node({ name: 'gone', status: 'revoked' })]).map((n) => n.name)).toEqual(['edge-1']);
	});
});
