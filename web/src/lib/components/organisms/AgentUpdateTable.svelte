<script lang="ts">
	import type { AgentUpdate } from '../../api/types.ts';
	import { t, tv } from '../../i18n/i18n.svelte.ts';
	import { agentTone } from '../../updates.ts';
	import Badge from '../atoms/Badge.svelte';

	interface Props {
		agents: readonly AgentUpdate[];
	}

	let { agents }: Props = $props();
</script>

{#if agents.length === 0}
	<p class="muted">{t('updates.agentsEmpty')}</p>
{:else}
	<div class="table-wrap">
		<table>
			<thead>
				<tr>
					<th>{t('updates.node')}</th>
					<th>{t('updates.version')}</th>
					<th>{t('updates.agentState')}</th>
				</tr>
			</thead>
			<tbody>
				{#each agents as agent (agent.node)}
					<tr>
						<td class="mono">{agent.node}</td>
						<td class="mono">{agent.version ?? '—'}</td>
						<td>
							<Badge tone={agentTone(agent.state)}>{tv('updates.agent', agent.state)}</Badge>
							{#if agent.error}<div class="small muted">{agent.error}</div>{/if}
						</td>
					</tr>
				{/each}
			</tbody>
		</table>
	</div>
{/if}
