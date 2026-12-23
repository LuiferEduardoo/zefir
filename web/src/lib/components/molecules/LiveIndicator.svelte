<script lang="ts">
	import { t } from '../../i18n/i18n.svelte.ts';
	import type { LiveStatus } from '../../stores/live.svelte.ts';
	import StatusDot from '../atoms/StatusDot.svelte';

	interface Props {
		status: LiveStatus;
	}

	let { status }: Props = $props();

	const view = $derived(
		status === 'open'
			? { tone: 'success' as const, text: t('shell.liveOpen') }
			: status === 'closed'
				? { tone: 'danger' as const, text: t('shell.liveClosed') }
				: status === 'connecting'
					? { tone: 'warning' as const, text: t('shell.liveConnecting') }
					: { tone: 'neutral' as const, text: t('shell.liveOffline') }
	);
</script>

<span class="live" title={t('shell.liveStreamTitle', { status: view.text })}>
	<StatusDot tone={view.tone} label={t('shell.liveEventsLabel', { status: view.text })} pulse={status === 'connecting'} />
	<span class="small">{view.text}</span>
</span>

<style>
	.live {
		display: inline-flex;
		align-items: center;
		gap: 0.4rem;
		color: var(--text-muted);
	}
</style>
