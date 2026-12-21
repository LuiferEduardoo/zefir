<script lang="ts">
	import type { ActivityItem } from '../../live-format.ts';
	import StatusDot from '../atoms/StatusDot.svelte';
	import Time from '../atoms/Time.svelte';

	interface Props {
		items: readonly ActivityItem[];
	}

	let { items }: Props = $props();
</script>

{#if items.length === 0}
	<p class="muted small">No activity since this page was opened. Health changes, alerts and shedding appear here live.</p>
{:else}
	<ol aria-live="polite">
		{#each items as item, i (i)}
			<li>
				<StatusDot tone={item.tone === 'info' ? 'neutral' : item.tone} label={item.tone} />
				<span class="text break">{item.text}</span>
				<span class="small muted when"><Time at={item.at} /></span>
			</li>
		{/each}
	</ol>
{/if}

<style>
	ol {
		list-style: none;
		margin: 0;
		padding: 0;
		display: flex;
		flex-direction: column;
	}
	li {
		display: flex;
		align-items: baseline;
		gap: 0.6rem;
		padding: 0.4rem 0;
		border-bottom: 1px solid var(--border);
	}
	li:last-child {
		border-bottom: none;
	}
	.text {
		flex: 1;
		min-width: 0;
	}
	.when {
		white-space: nowrap;
	}
</style>
