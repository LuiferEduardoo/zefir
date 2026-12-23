<script lang="ts">
	import type { ServiceHealth } from '../../api/types.ts';
	import { t, tv } from '../../i18n/i18n.svelte.ts';
	import Badge from '../atoms/Badge.svelte';
	import ServiceRefLink from '../molecules/ServiceRefLink.svelte';
	import Time from '../atoms/Time.svelte';

	interface Props {
		health: readonly ServiceHealth[];
	}

	let { health }: Props = $props();

	const tone = (state: string) => (state === 'healthy' ? 'success' : state === 'unhealthy' ? 'danger' : 'neutral');
</script>

{#if health.length === 0}
	<p class="muted small">{t('ops.health.empty')}</p>
{:else}
	<div class="table-wrap">
		<table>
			<thead>
				<tr>
					<th>{t('ops.service')}</th>
					<th>{t('ops.state')}</th>
					<th>{t('ops.health.since')}</th>
					<th>{t('ops.health.restarts')}</th>
					<th>{t('ops.health.lastError')}</th>
				</tr>
			</thead>
			<tbody>
				{#each health as h (h.service?.id)}
					<tr>
						<td>
							{#if h.service}
								<ServiceRefLink project={h.service.project} name={h.service.name} />
							{/if}
						</td>
						<td>
							<Badge tone={tone(h.state)}>{tv('state', h.state)}</Badge>
							{#if h.crash_looping}<Badge tone="danger">{t('ops.health.crashLooping')}</Badge>{/if}
						</td>
						<td class="small"><Time at={h.since} /></td>
						<td>{h.restarts ?? 0}</td>
						<td class="small muted break">{h.last_error ?? ''}</td>
					</tr>
				{/each}
			</tbody>
		</table>
	</div>
{/if}
