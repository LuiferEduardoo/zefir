<script lang="ts">
	import type { LiveStatus } from '../../stores/live.svelte.ts';
	import StatusDot from '../atoms/StatusDot.svelte';

	interface Props {
		status: LiveStatus;
	}

	let { status }: Props = $props();

	const view = $derived(
		status === 'open'
			? { tone: 'success' as const, text: 'Live' }
			: status === 'closed'
				? { tone: 'danger' as const, text: 'Disconnected' }
				: status === 'connecting'
					? { tone: 'warning' as const, text: 'Connecting…' }
					: { tone: 'neutral' as const, text: 'Offline' }
	);
</script>

<span class="live" title="Live event stream: {view.text}">
	<StatusDot tone={view.tone} label="Live events: {view.text}" pulse={status === 'connecting'} />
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
