// Editing model of the Priority Shedding policy form.

import type { SheddingLevels, SheddingPolicy } from './api/types.ts';
import { t, tv } from './i18n/i18n.svelte.ts';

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
		if (memory === null) errors[`${key}.memory`] = t('ops.policy.percentError');
		if (cpu === null) errors[`${key}.cpu`] = t('ops.policy.percentError');
		if (sustain === null) errors[`${key}.sustain`] = t('ops.policy.secondsError');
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
	if (seconds(draft.cooldown) === null) errors.cooldown = t('ops.policy.secondsError');
	if (seconds(draft.stagger) === null) errors.stagger = t('ops.policy.secondsError');
	return { policy: Object.keys(errors).length ? null : policy, errors };
}

/** Human label of a shedding phase (unknown phases are shown as they are). */
export function phaseLabel(phase: string): string {
	return tv('ops.phase', phase);
}
