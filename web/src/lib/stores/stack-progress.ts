// The deployments of the services of a new project, one level after another
// (a catalog template or an imported Compose file).

import type { Deployment } from '../api/types.ts';
import { instantiationProgress, progressFinished } from '../catalog.ts';
import { poll } from '../poll.ts';
import { api } from './session.svelte.ts';

/** The latest deployment of each service (`null`: none yet). */
export type LatestDeployments = Record<string, Deployment | null>;

/**
 * Calls `update` with the latest deployments until every one succeeded or the
 * chain stopped. Returns the function that stops it earlier.
 */
export function followStack(
	project: string,
	deployOrder: readonly (readonly string[])[],
	update: (latest: LatestDeployments) => void
): () => void {
	const services = deployOrder.flat();
	let latest: LatestDeployments = {};
	const refresh = async (): Promise<boolean> => {
		const lists = await Promise.all(
			services.map((s) => api.deployments.listForService(project, s, 1).catch(() => undefined))
		);
		latest = { ...latest };
		services.forEach((s, i) => {
			const list = lists[i];
			if (list) latest[s] = list[0] ?? null;
		});
		update(latest);
		return !progressFinished(instantiationProgress(deployOrder, latest));
	};
	void refresh().catch(() => {});
	return poll(refresh, 2000);
}
