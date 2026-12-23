<script lang="ts">
	import type { DeploymentEvent } from '../../api/types.ts';
	import { statusTone } from '../../deployments.ts';
	import { formatTimestamp, humanize } from '../../format.ts';
	import { t, tv } from '../../i18n/i18n.svelte.ts';
	import Badge from '../atoms/Badge.svelte';

	interface Props {
		events: readonly DeploymentEvent[];
	}

	let { events }: Props = $props();
</script>

{#if events.length === 0}
	<p class="muted small">{t('workloads.noProgress')}</p>
{:else}
	<ol>
		{#each events as event, i (i)}
			<li>
				<span class="small muted mono when">{formatTimestamp(event.at)}</span>
				<Badge tone={statusTone(event.status)}>{tv('status', event.status, humanize)}</Badge>
				<span class="break">{event.message}</span>
			</li>
		{/each}
	</ol>
{/if}

<style>
	ol {
		list-style: none;
		margin: 0;
		padding: 0 0 0 0.75rem;
		border-left: 2px solid var(--border);
		display: flex;
		flex-direction: column;
		gap: 0.6rem;
	}
	li {
		display: flex;
		flex-wrap: wrap;
		align-items: baseline;
		gap: 0.5rem;
	}
	.when {
		white-space: nowrap;
	}
</style>
