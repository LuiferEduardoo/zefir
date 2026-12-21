// Editing model of the Priority Shedding policy form.

import type { SheddingLevels, SheddingPolicy } from './api/types.ts';

export interface LevelsDraft {
	memory: string;
	cpu: string;
	sustain: string;
}

export interface PolicyDraft {
	enabled: boolean;
	expendable: LevelsDraft;
	normal: LevelsDraft;
	recovery: LevelsDraft;
	cooldown: string;
	stagger: string;
}

const levels = (l: SheddingLevels): LevelsDraft => ({
	memory: String(l.memory_percent),
	cpu: String(l.cpu_percent),
	sustain: String(l.sustain_secs)
});

export function policyToDraft(p: SheddingPolicy): PolicyDraft {
	return {
		enabled: p.enabled,
		expendable: levels(p.expendable),
		normal: levels(p.normal),
		recovery: levels(p.recovery),
		cooldown: String(p.cooldown_secs),
		stagger: String(p.stagger_secs)
	};
}

function percent(value: string): number | null {
	const v = value.trim();
	if (!/^\d+(\.\d+)?$/.test(v)) return null;
	const n = Number(v);
	return n >= 0 && n <= 100 ? n : null;
}

function seconds(value: string): number | null {
	const v = value.trim();
	if (!/^\d+$/.test(v)) return null;
	return Number(v);
}

/**
 * Validates the draft's numbers; coherence between levels (recovery below the
 * triggers, …) is checked by the server, which answers `400` with the reason.
 */
export function draftToPolicy(draft: PolicyDraft): { policy: SheddingPolicy | null; errors: Record<string, string> } {
	const errors: Record<string, string> = {};
	const read = (key: 'expendable' | 'normal' | 'recovery'): SheddingLevels => {
		const d = draft[key];
		const memory = percent(d.memory);
		const cpu = percent(d.cpu);
		const sustain = seconds(d.sustain);
		if (memory === null) errors[`${key}.memory`] = 'Use a percentage (0-100).';
		if (cpu === null) errors[`${key}.cpu`] = 'Use a percentage (0-100).';
		if (sustain === null) errors[`${key}.sustain`] = 'Use whole seconds.';
		return { memory_percent: memory ?? 0, cpu_percent: cpu ?? 0, sustain_secs: sustain ?? 0 };
	};
	const policy: SheddingPolicy = {
		enabled: draft.enabled,
		expendable: read('expendable'),
		normal: read('normal'),
		recovery: read('recovery'),
		cooldown_secs: seconds(draft.cooldown) ?? 0,
		stagger_secs: seconds(draft.stagger) ?? 0
	};
	if (seconds(draft.cooldown) === null) errors.cooldown = 'Use whole seconds.';
	if (seconds(draft.stagger) === null) errors.stagger = 'Use whole seconds.';
	return { policy: Object.keys(errors).length ? null : policy, errors };
}

/** Human label of a shedding phase. */
export function phaseLabel(phase: string): string {
	switch (phase) {
		case 'normal':
			return 'Normal';
		case 'shedding_t3':
			return 'Shedding expendable services';
		case 'shedding_t2':
			return 'Shedding normal and expendable services';
		case 'recovering':
			return 'Recovering';
		default:
			return phase;
	}
}
