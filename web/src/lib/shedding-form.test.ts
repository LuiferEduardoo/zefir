import { afterEach, describe, expect, it } from 'vitest';
import type { SheddingPolicy } from './api/types.ts';
import { i18n } from './i18n/i18n.svelte.ts';
import { draftToPolicy, phaseLabel, policyToDraft } from './shedding-form.ts';

afterEach(() => {
	i18n.locale = 'en';
});

const policy: SheddingPolicy = {
	enabled: true,
	expendable: { memory_percent: 85, cpu_percent: 95, sustain_secs: 60 },
	normal: { memory_percent: 95, cpu_percent: 100, sustain_secs: 30 },
	recovery: { memory_percent: 65, cpu_percent: 80, sustain_secs: 300 },
	cooldown_secs: 120,
	stagger_secs: 30
};

describe('shedding form', () => {
	it('round-trips a policy', () => {
		expect(draftToPolicy(policyToDraft(policy))).toEqual({ policy, errors: {} });
	});

	it('accepts decimals and reports invalid numbers', () => {
		const draft = policyToDraft(policy);
		draft.expendable.memory = '85.5';
		draft.normal.cpu = '120';
		draft.recovery.sustain = '1.5';
		draft.cooldown = '';
		const { policy: result, errors } = draftToPolicy(draft);
		expect(result).toBeNull();
		expect(Object.keys(errors).sort()).toEqual(['cooldown', 'normal.cpu', 'recovery.sustain']);
	});

	it('labels phases', () => {
		expect(phaseLabel('shedding_t3')).toBe('Shedding expendable services');
		expect(phaseLabel('other')).toBe('other');
	});

	it('translates phases and validation messages', () => {
		i18n.locale = 'es';
		expect(phaseLabel('shedding_t3')).toBe('Descargando servicios prescindibles');
		const { errors } = draftToPolicy({ ...policyToDraft(policy), cooldown: 'x' });
		expect(errors.cooldown).toBe('Usar segundos enteros.');
	});
});
