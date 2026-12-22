<script lang="ts">
	import type { Rollout } from '../../api/types.ts';
	import { rolloutTone, statusTone } from '../../deployments.ts';
	import { humanize, shortId } from '../../format.ts';
	import Badge from '../atoms/Badge.svelte';

	interface Props {
		rollout: Rollout;
		/** The deployment being viewed, highlighted in the list. */
		current?: string;
	}

	let { rollout, current }: Props = $props();

	const query = $derived(
		new URLSearchParams({ project: rollout.service.project, service: rollout.service.name }).toString()
	);
	const counts = $derived.by(() => {
		const succeeded = rollout.deployments.filter((d) => d.status === 'succeeded').length;
		const failed = rollout.deployments.filter((d) => d.status === 'failed').length;
		return { succeeded, failed, total: rollout.deployments.length };
	});
</script>

<div class="stack">
	<p class="row small">
		<Badge tone={rolloutTone(rollout.status)}>{humanize(rollout.status)}</Badge>
		<span class="muted">
			{counts.succeeded} of {counts.total} nodes succeeded{counts.failed ? `, ${counts.failed} failed` : ''}
		</span>
	</p>
	<div class="table-wrap">
		<table>
			<thead>
				<tr><th>Node</th><th>Deployment</th><th>Status</th></tr>
			</thead>
			<tbody>
				{#each rollout.deployments as d (d.id)}
					<tr class={{ current: d.id === current }}>
						<td>
							{#if d.node}<a href="/fleet/{encodeURIComponent(d.node)}">{d.node}</a>{:else}<span class="muted">—</span>{/if}
						</td>
						<td>
							{#if d.id === current}
								<span class="mono">{shortId(d.id)}</span> <span class="small muted">(this one)</span>
							{:else}
								<a class="mono" href="/deployments/{d.id}?{query}">{shortId(d.id)}</a>
							{/if}
						</td>
						<td>
							<Badge tone={statusTone(d.status)}>{humanize(d.status)}</Badge>
							{#if d.error}<div class="small error break">{d.error}</div>{/if}
						</td>
					</tr>
				{/each}
			</tbody>
		</table>
	</div>
</div>

<style>
	.current {
		background: var(--surface-2);
	}
	.error {
		color: var(--danger);
	}
</style>
