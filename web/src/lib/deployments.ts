// Deployment status helpers.

import type { DeploymentStatus } from './api/types.ts';
import type { Tone } from './components/atoms/tone.ts';

const TERMINAL: readonly DeploymentStatus[] = ['succeeded', 'failed'];

/** A deployment that will not change any more. */
export const isTerminal = (status: DeploymentStatus): boolean => TERMINAL.includes(status);

export function statusTone(status: DeploymentStatus): Tone {
	if (status === 'succeeded') return 'success';
	if (status === 'failed') return 'danger';
	if (status === 'rolling_back') return 'warning';
	return 'info';
}

/** Duration of a deployment so far (or in total), in ms. */
export function deploymentDuration(d: { started_at: number; finished_at: number | null }, now: number): number {
	return Math.max(0, (d.finished_at ?? now) - d.started_at);
}
