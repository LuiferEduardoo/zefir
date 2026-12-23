// The self-update in the dashboard: what the banner says and the checks of the
// settings form (docs/updates.md).

import type { AgentUpdate, UpdateRun, UpdateSettings, UpdateStatus } from './api/types.ts';
import type { Tone } from './components/atoms/tone.ts';
import type { MessageKey } from './i18n/i18n.svelte.ts';

/** What the banner announces, if anything: a newer release of the same major
 * version that can be applied, or a new major version. */
export function bannerFor(
	status: UpdateStatus | null | undefined
): { key: MessageKey; version: string } | null {
	const version = status?.latest?.version;
	if (!status || !version) return null;
	if (status.status === 'available') return { key: 'updates.banner', version };
	if (status.status === 'major_upgrade') return { key: 'updates.bannerMajor', version };
	return null;
}

/** Whether `value` is a time of day, `HH:MM`. */
export function isTime(value: string): boolean {
	const match = /^(\d{2}):(\d{2})$/.exec(value.trim());
	return match !== null && Number(match[1]) <= 23 && Number(match[2]) <= 59;
}

/** The errors of the settings form, by field (message keys). */
export function settingsErrors(settings: UpdateSettings): Partial<Record<'start' | 'end', MessageKey>> {
	const errors: Partial<Record<'start' | 'end', MessageKey>> = {};
	if (!isTime(settings.window.start)) errors.start = 'updates.timeInvalid';
	if (!isTime(settings.window.end)) errors.end = 'updates.timeInvalid';
	if (!errors.start && !errors.end && settings.window.start.trim() === settings.window.end.trim()) {
		errors.end = 'updates.windowSame';
	}
	return errors;
}

/** The tone of an agent's state. */
export function agentTone(state: AgentUpdate['state']): Tone {
	switch (state) {
		case 'up_to_date':
		case 'updated':
			return 'success';
		case 'behind':
		case 'updating':
			return 'info';
		case 'failed':
			return 'danger';
		case 'unsupported':
			return 'warning';
		default:
			return 'neutral';
	}
}

/** The tone of an updater run's phase. */
export function phaseTone(phase: UpdateRun['phase']): Tone {
	switch (phase) {
		case 'succeeded':
			return 'success';
		case 'rolled_back':
			return 'warning';
		case 'failed':
			return 'danger';
		default:
			return 'info';
	}
}

/** Whether "Apply now" has something to do: a release to install, or nodes that lag. */
export function canApply(status: UpdateStatus): boolean {
	return (
		status.request === null &&
		((status.available && status.updater_installed) || status.agents.some((a) => a.state === 'behind'))
	);
}
