// Deployment status helpers.

import type { DeploymentStatus, DeploymentTargets, RolloutStatus } from './api/types.ts';
import type { Tone } from './components/atoms/tone.ts';
import { t } from './i18n/i18n.svelte.ts';
import { parseSlugList } from './nodes.ts';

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

/** The tone of a rollout's aggregate status. */
export function rolloutTone(status: RolloutStatus): Tone {
	if (status === 'succeeded') return 'success';
	if (status === 'failed') return 'danger';
	if (status === 'partial') return 'warning';
	return 'info';
}

/**
 * The `targets` of a deploy or rollback: `undefined` (every placed node) when
 * neither nodes nor tags are chosen. Tags are typed as text.
 */
export function targetsBody(
	nodes: readonly string[],
	tagsText: string
): { targets: DeploymentTargets | undefined; error: string | null } {
	const tags = parseSlugList(tagsText);
	if (tags.error) return { targets: undefined, error: tags.error };
	const targets: DeploymentTargets = {};
	if (nodes.length) targets.nodes = [...new Set(nodes)].sort();
	if (tags.values.length) targets.tags = tags.values;
	return { targets: Object.keys(targets).length ? targets : undefined, error: null };
}

/** A short description of a rollout's targets for messages ("on edge-1, edge-2"). */
export function rolloutSummary(nodes: readonly (string | null)[]): string {
	const named = nodes.filter((n): n is string => !!n);
	if (named.length === 0) return '';
	const text =
		named.length === 1
			? t('workloads.onNode', { node: named[0] })
			: t('workloads.onNodes', { count: named.length, nodes: named.join(', ') });
	return ` ${text}`;
}
