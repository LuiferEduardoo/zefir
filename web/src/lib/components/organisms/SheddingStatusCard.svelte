<script lang="ts">
	import type { SheddingStatus } from '../../api/types.ts';
	import { servicePath } from '../../api/endpoints.ts';
	import { phaseLabel } from '../../shedding-form.ts';
	import Badge from '../atoms/Badge.svelte';
	import ServiceRefLink from '../molecules/ServiceRefLink.svelte';
	import { projectNames } from '../../stores/projects.svelte.ts';
	import Time from '../atoms/Time.svelte';

	interface Props {
		status: SheddingStatus;
	}

	let { status }: Props = $props();

	const phaseTone = $derived(
		status.phase === 'normal' ? 'success' : status.phase === 'recovering' ? 'info' : 'warning'
	);
</script>

<div class="stack">
	<div class="row">
		<Badge tone={phaseTone}>{phaseLabel(status.phase)}</Badge>
		{#if !status.enabled}<Badge>disabled (measuring only)</Badge>{/if}
		{#if status.paused}<Badge tone="warning">paused</Badge>{/if}
		<span class="small muted">since <Time at={status.since} /> · policy from {status.policy_source}</span>
	</div>

	{#if status.last_action}
		<p class="small">
			Last action: <strong>{status.last_action.kind}</strong>
			{status.last_action.services.map((s) => `${projectNames.label(s.project)}/${s.name}`).join(', ') || '—'},
			<Time at={status.last_action.at} />
		</p>
	{/if}

	<h3>Shed services</h3>
	{#if status.shed.length === 0}
		<p class="small muted">None: every service runs.</p>
	{:else}
		<div class="table-wrap">
			<table>
				<thead><tr><th>Order</th><th>Service</th><th>Tier</th><th>Shed</th></tr></thead>
				<tbody>
					{#each status.shed as s, i (s.id)}
						<tr>
							<td>{i + 1}</td>
							<td>
								<ServiceRefLink project={s.project} name={s.name} />
								{#if status.pinned.includes(s.id)}<Badge tone="info">pinned</Badge>{/if}
							</td>
							<td>{s.tier}</td>
							<td class="small"><Time at={s.since} /></td>
						</tr>
					{/each}
				</tbody>
			</table>
		</div>
	{/if}

	{#if status.restored.length}
		<p class="small">
			Restored this cycle: {#each status.restored as s, i (s.id)}{#if i > 0}, {/if}<ServiceRefLink
					project={s.project}
					name={s.name}
				/>{/each}
		</p>
	{/if}
	{#if status.pinned.length}
		<p class="small muted">
			{status.pinned.length} pinned service{status.pinned.length === 1 ? '' : 's'} (started by an operator while shed) will
			not be shed again until shedding ends.
		</p>
	{/if}
</div>
