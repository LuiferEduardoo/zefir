<script lang="ts">
	import type { Alert } from '../../api/types.ts';
	import { t, tv } from '../../i18n/i18n.svelte.ts';
	import Badge from '../atoms/Badge.svelte';
	import Time from '../atoms/Time.svelte';

	interface Props {
		alerts: readonly Alert[];
		/** Shown when there is no alert (default: "No alerts."). */
		empty?: string;
	}

	let { alerts, empty }: Props = $props();

	/** "not notified (rate limited)": why a firing alert was not sent. */
	const notified = (alert: Alert): string =>
		alert.notified_at
			? t('ops.alert.notified')
			: alert.suppressed
				? t('ops.alert.notNotifiedReason', {
						reason: tv('ops.alert.suppressed', alert.suppressed, (s) => s.replace('_', ' '))
					})
				: t('ops.alert.notNotified');

	const severityTone = (s: Alert['severity']) => (s === 'critical' ? 'danger' : s === 'warning' ? 'warning' : 'info');
</script>

{#if alerts.length === 0}
	<p class="muted small">{empty ?? t('ops.alerts.noAlerts')}</p>
{:else}
	<ul>
		{#each alerts as alert (alert.id)}
			<li>
				<div class="row">
					<Badge tone={severityTone(alert.severity)}>{tv('severity', alert.severity)}</Badge>
					<Badge tone={alert.status === 'firing' ? 'danger' : 'success'}>{tv('state', alert.status)}</Badge>
					<strong class="break">{alert.title}</strong>
				</div>
				<p class="small break">{alert.message}</p>
				<p class="small muted">
					<Time at={alert.created_at} />
					{#if alert.resolved_at}· {t('ops.alert.resolved')} <Time at={alert.resolved_at} />{/if}
					{#if alert.node}· {t('ops.alert.node', { node: alert.node })}{/if}
					· {notified(alert)}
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
