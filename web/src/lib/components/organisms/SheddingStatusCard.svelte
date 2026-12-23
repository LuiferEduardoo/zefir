<script lang="ts">
	import type { SheddingStatus } from '../../api/types.ts';
	import { servicePath } from '../../api/endpoints.ts';
	import { t, tn, tv } from '../../i18n/i18n.svelte.ts';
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
		{#if !status.enabled}<Badge>{t('ops.shedding.disabled')}</Badge>{/if}
		{#if status.paused}<Badge tone="warning">{t('ops.shedding.paused')}</Badge>{/if}
		<span class="small muted">
			{t('ops.shedding.since')} <Time at={status.since} /> ·
			{t('ops.shedding.policyFrom', { source: tv('ops.shedding.source', status.policy_source) })}
		</span>
	</div>

	{#if status.last_action}
		<p class="small">
			{t('ops.shedding.lastAction')} <strong>{tv('ops.shedding.action', status.last_action.kind)}</strong>
			{status.last_action.services.map((s) => `${projectNames.label(s.project)}/${s.name}`).join(', ') || '—'},
			<Time at={status.last_action.at} />
		</p>
	{/if}

	<h3>{t('ops.shedding.shedServices')}</h3>
	{#if status.shed.length === 0}
		<p class="small muted">{t('ops.shedding.noneShed')}</p>
	{:else}
		<div class="table-wrap">
			<table>
				<thead>
					<tr>
						<th>{t('ops.shedding.order')}</th>
						<th>{t('ops.service')}</th>
						<th>{t('ops.shedding.tier')}</th>
						<th>{t('ops.shedding.shed')}</th>
					</tr>
				</thead>
				<tbody>
					{#each status.shed as s, i (s.id)}
						<tr>
							<td>{i + 1}</td>
							<td>
								<ServiceRefLink project={s.project} name={s.name} />
								{#if status.pinned.includes(s.id)}<Badge tone="info">{t('ops.shedding.pinned')}</Badge>{/if}
							</td>
							<td>{tv('tier', s.tier)}</td>
							<td class="small"><Time at={s.since} /></td>
						</tr>
					{/each}
				</tbody>
			</table>
		</div>
	{/if}

	{#if status.restored.length}
		<p class="small">
			{t('ops.shedding.restoredThisCycle')} {#each status.restored as s, i (s.id)}{#if i > 0}, {/if}<ServiceRefLink
					project={s.project}
					name={s.name}
				/>{/each}
		</p>
	{/if}
	{#if status.pinned.length}
		<p class="small muted">
			{tn('ops.shedding.pinnedNote', status.pinned.length)}
		</p>
	{/if}
</div>
