import { describe, expect, it } from 'vitest';
import { status } from './updates-fixture.ts';
import { agentTone, bannerFor, canApply, isTime, phaseTone, settingsErrors } from './updates.ts';

describe('updates', () => {
	it('announces available releases and new majors only', () => {
		expect(bannerFor(status())).toEqual({ key: 'updates.banner', version: '0.3.0' });
		expect(bannerFor(status({ status: 'major_upgrade', available: false }))).toEqual({
			key: 'updates.bannerMajor',
			version: '0.3.0'
		});
		expect(bannerFor(status({ status: 'up_to_date', available: false }))).toBeNull();
		expect(bannerFor(status({ status: 'not_installable', available: false }))).toBeNull();
		expect(bannerFor(status({ latest: null }))).toBeNull();
		expect(bannerFor(null)).toBeNull();
	});

	it('checks times and windows', () => {
		expect(isTime('03:00')).toBe(true);
		expect(isTime('23:59')).toBe(true);
		for (const bad of ['24:00', '3:00', '03:60', 'aa:bb', '']) expect(isTime(bad), bad).toBe(false);
		expect(settingsErrors({ mode: 'automatic', window: { start: '22:00', end: '02:00' } })).toEqual({});
		expect(settingsErrors({ mode: 'notify', window: { start: '25:00', end: '02:00' } })).toEqual({
			start: 'updates.timeInvalid'
		});
		expect(settingsErrors({ mode: 'notify', window: { start: '03:00', end: '03:00' } })).toEqual({
			end: 'updates.windowSame'
		});
	});

	it('gives tones to states and phases', () => {
		expect(agentTone('failed')).toBe('danger');
		expect(agentTone('updated')).toBe('success');
		expect(agentTone('offline')).toBe('neutral');
		expect(phaseTone('rolled_back')).toBe('warning');
		expect(phaseTone('downloading')).toBe('info');
	});

	it('applies only with something to do', () => {
		expect(canApply(status())).toBe(true);
		expect(canApply(status({ updater_installed: false }))).toBe(false);
		expect(canApply(status({ request: { version: '0.3.0', requested_at: 1 } }))).toBe(false);
		const lagging = status({
			status: 'up_to_date',
			available: false,
			agents: [{ node: 'edge-1', version: '0.1.0', state: 'behind', error: null }]
		});
		expect(canApply(lagging)).toBe(true);
		expect(canApply(status({ status: 'up_to_date', available: false }))).toBe(false);
	});
});
