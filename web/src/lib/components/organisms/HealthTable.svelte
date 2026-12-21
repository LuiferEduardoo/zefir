<script lang="ts">
	import type { ServiceHealth } from '../../api/types.ts';
	import { servicePath } from '../../api/endpoints.ts';
	import Badge from '../atoms/Badge.svelte';
	import Time from '../atoms/Time.svelte';

	interface Props {
		health: readonly ServiceHealth[];
	}

	let { health }: Props = $props();

	const tone = (state: string) => (state === 'healthy' ? 'success' : state === 'unhealthy' ? 'danger' : 'neutral');
</script>

{#if health.length === 0}
	<p class="muted small">No monitored service yet. Services are monitored once deployed.</p>
{:else}
	<div class="table-wrap">
		<table>
			<thead>
				<tr><th>Service</th><th>State</th><th>Since</th><th>Restarts</th><th>Last error</th></tr>
			</thead>
			<tbody>
				{#each health as h (h.service?.id)}
					<tr>
						<td>
							{#if h.service}
								<a href="/projects{servicePath(h.service.project, h.service.name)}">{h.service.project}/{h.service.name}</a>
							{/if}
						</td>
						<td>
							<Badge tone={tone(h.state)}>{h.state}</Badge>
							{#if h.crash_looping}<Badge tone="danger">crash looping</Badge>{/if}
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
