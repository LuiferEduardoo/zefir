<script lang="ts">
	import type { Alert } from '../../api/types.ts';
	import Badge from '../atoms/Badge.svelte';
	import Time from '../atoms/Time.svelte';

	interface Props {
		alerts: readonly Alert[];
		empty?: string;
	}

	let { alerts, empty = 'No alerts.' }: Props = $props();

	const severityTone = (s: Alert['severity']) => (s === 'critical' ? 'danger' : s === 'warning' ? 'warning' : 'info');
</script>

{#if alerts.length === 0}
	<p class="muted small">{empty}</p>
{:else}
	<ul>
		{#each alerts as alert (alert.id)}
			<li>
				<div class="row">
					<Badge tone={severityTone(alert.severity)}>{alert.severity}</Badge>
					<Badge tone={alert.status === 'firing' ? 'danger' : 'success'}>{alert.status}</Badge>
					<strong class="break">{alert.title}</strong>
				</div>
				<p class="small break">{alert.message}</p>
				<p class="small muted">
					<Time at={alert.created_at} />
					{#if alert.resolved_at}· resolved <Time at={alert.resolved_at} />{/if}
					{#if alert.node}· node {alert.node}{/if}
					· {alert.notified_at ? 'notified' : `not notified${alert.suppressed ? ` (${alert.suppressed.replace('_', ' ')})` : ''}`}
				</p>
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
	}
	li {
		display: flex;
		flex-direction: column;
		gap: 0.25rem;
		padding: 0.6rem 0;
		border-bottom: 1px solid var(--border);
	}
	li:last-child {
		border-bottom: none;
	}
</style>
