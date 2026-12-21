import { describe, expect, it } from 'vitest';
import { deploymentDuration, isTerminal, statusTone } from './deployments.ts';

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
});
