<script lang="ts">
	import type { NodeInfo } from '../../api/types.ts';
	import { t } from '../../i18n/i18n.svelte.ts';
	import { lastSeen, nodeLabel, nodeTone } from '../../nodes.ts';
	import StatusDot from '../atoms/StatusDot.svelte';
	import Time from '../atoms/Time.svelte';

	interface Props {
		nodes: readonly NodeInfo[];
	}

	let { nodes }: Props = $props();
</script>

{#if nodes.length === 0}
	<p class="muted small">{t('ops.node.noneRegistered')}</p>
{:else}
	<ul>
		{#each nodes as node (node.name)}
			<li>
				<StatusDot tone={nodeTone(node)} label={nodeLabel(node)} />
				<strong>{node.name}</strong>
				<span class="muted small">{nodeLabel(node)} · {t('ops.node.lastSeenInline')} <Time at={lastSeen(node)} /></span>
			</li>
		{/each}
	</ul>
{/if}

<style>
	ul {
		list-style: none;
		margin: 0;
		padding: 0;
		display: flex;
		flex-direction: column;
		gap: 0.4rem;
	}
	li {
		display: flex;
		align-items: center;
		flex-wrap: wrap;
		gap: 0.5rem;
	}
</style>
