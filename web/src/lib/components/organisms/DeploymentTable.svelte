<script lang="ts">
	import type { Deployment, ServiceRef } from '../../api/types.ts';
	import { deploymentDuration, statusTone } from '../../deployments.ts';
	import { formatDurationMs, humanize, shortId } from '../../format.ts';
	import { t, tv } from '../../i18n/i18n.svelte.ts';
	import { clock } from '../../stores/clock.svelte.ts';
	import Badge from '../atoms/Badge.svelte';
	import ServiceRefLink from '../molecules/ServiceRefLink.svelte';
	import Time from '../atoms/Time.svelte';

	interface Props {
		deployments: readonly Deployment[];
		/** Show the service column (cross-service listings). */
		showService?: boolean;
		/** The service of a per-service listing (its items carry no service). */
		service?: Pick<ServiceRef, 'project' | 'name'>;
		empty?: string;
		/** Show the node column (default: when any deployment names a node). */
		showNode?: boolean;
	}

	let { deployments, showService = false, service, empty, showNode }: Props = $props();

	const nodeColumn = $derived(showNode ?? deployments.some((d) => d.node));

	// `GET /deployments/{id}` does not name the service: pass it along for the detail page.
	function href(d: Deployment): string {
		const ref = d.service ?? service;
		if (!ref) return `/deployments/${d.id}`;
		const query = new URLSearchParams({ project: ref.project, service: ref.name });
		return `/deployments/${d.id}?${query.toString()}`;
	}
</script>

{#if deployments.length === 0}
	<p class="muted small">{empty ?? t('workloads.noDeployments')}</p>
{:else}
	<div class="table-wrap">
		<table>
			<thead>
				<tr>
					<th>{t('workloads.deployment')}</th>
					{#if showService}<th>{t('workloads.service')}</th>{/if}
					{#if nodeColumn}<th>{t('workloads.node')}</th>{/if}
					<th>{t('workloads.status')}</th>
					<th>{t('workloads.trigger')}</th>
					<th>{t('workloads.started')}</th>
					<th>{t('workloads.duration')}</th>
				</tr>
			</thead>
			<tbody>
				{#each deployments as d (d.id)}
					<tr>
						<td>
							<a class="mono" href={href(d)}>{shortId(d.id)}</a>
							{#if d.image}<div class="small muted mono break">{d.image}</div>{/if}
						</td>
						{#if showService}
							<td>
								{#if d.service}
									<ServiceRefLink project={d.service.project} name={d.service.name} />
								{/if}
							</td>
						{/if}
						{#if nodeColumn}
							<td>
								{#if d.node}<a href="/fleet/{encodeURIComponent(d.node)}">{d.node}</a>{:else}<span class="muted">—</span>{/if}
							</td>
						{/if}
						<td>
							<Badge tone={statusTone(d.status)}>{tv('status', d.status, humanize)}</Badge>
							{#if d.error}<div class="small error break">{d.error}</div>{/if}
						</td>
						<td class="small">{tv('trigger', d.trigger)}</td>
						<td class="small"><Time at={d.started_at} /></td>
						<td class="small">{formatDurationMs(deploymentDuration(d, clock.now))}</td>
					</tr>
				{/each}
			</tbody>
		</table>
	</div>
{/if}

<style>
	.error {
		color: var(--danger);
	}
</style>
