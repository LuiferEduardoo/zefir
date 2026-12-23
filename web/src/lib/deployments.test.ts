import { afterEach, describe, expect, it } from 'vitest';
import { i18n } from './i18n/i18n.svelte.ts';
import { deploymentDuration, isTerminal, rolloutSummary, rolloutTone, statusTone, targetsBody } from './deployments.ts';

describe('deployments', () => {
	it('knows terminal statuses and tones', () => {
		expect(isTerminal('succeeded')).toBe(true);
		expect(isTerminal('failed')).toBe(true);
		expect(isTerminal('probing')).toBe(false);
		expect(statusTone('failed')).toBe('danger');
		expect(statusTone('rolling_back')).toBe('warning');
		expect(statusTone('pulling')).toBe('info');
	});

	it('measures running and finished deployments', () => {
		expect(deploymentDuration({ started_at: 1000, finished_at: 4000 }, 9000)).toBe(3000);
		expect(deploymentDuration({ started_at: 1000, finished_at: null }, 9000)).toBe(8000);
	});

	it('gives rollouts a tone', () => {
		expect(rolloutTone('running')).toBe('info');
		expect(rolloutTone('succeeded')).toBe('success');
		expect(rolloutTone('partial')).toBe('warning');
		expect(rolloutTone('failed')).toBe('danger');
	});

	it('builds targets only when something narrows the rollout', () => {
		expect(targetsBody([], '  ')).toEqual({ targets: undefined, error: null });
		expect(targetsBody(['edge-2', 'edge-1', 'edge-2'], '')).toEqual({
			targets: { nodes: ['edge-1', 'edge-2'] },
			error: null
		});
		expect(targetsBody([], 'prod, arm64 prod')).toEqual({ targets: { tags: ['arm64', 'prod'] }, error: null });
		expect(targetsBody(['edge-1'], 'Prod').error).toMatch(/"Prod"/);
	});

	it('summarizes the nodes of a rollout', () => {
		expect(rolloutSummary([])).toBe('');
		expect(rolloutSummary([null])).toBe('');
		expect(rolloutSummary(['edge-1'])).toBe(' on edge-1');
		expect(rolloutSummary(['edge-1', 'edge-2'])).toBe(' on 2 nodes (edge-1, edge-2)');
	});
});

describe('deployments in Spanish', () => {
	afterEach(() => {
		i18n.locale = 'en';
	});

	it('summarizes rollout targets in Spanish', () => {
		i18n.locale = 'es';
		expect(rolloutSummary(['edge-1'])).toBe(' en edge-1');
		expect(rolloutSummary(['edge-1', 'edge-2'])).toBe(' en 2 nodos (edge-1, edge-2)');
	});
});
