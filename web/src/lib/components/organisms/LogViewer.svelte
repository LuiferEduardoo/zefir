<script lang="ts">
	import type { LogEnd } from '../../api/types.ts';
	import { formatClock } from '../../format.ts';
	import { formatInteger, t, tn } from '../../i18n/i18n.svelte.ts';
	import type { LogEntry, LogStatus } from '../../logs.svelte.ts';
	import Badge from '../atoms/Badge.svelte';
	import Notice from '../molecules/Notice.svelte';

	interface Props {
		lines: readonly LogEntry[];
		status: LogStatus;
		end: LogEnd | null;
		error: string | null;
		dropped: number;
		/** Keep the view scrolled to the newest line. */
		autoscroll: boolean;
		showTimestamps: boolean;
		filter: string;
		streamFilter: 'all' | 'stdout' | 'stderr';
		/** Prefix each line with its node (merged streams of several nodes). */
		showNode?: boolean;
	}

	let {
		lines,
		status,
		end,
		error,
		dropped,
		autoscroll,
		showTimestamps,
		filter,
		streamFilter,
		showNode = false
	}: Props = $props();

	let viewport = $state<HTMLDivElement | null>(null);

	const visible = $derived.by(() => {
		const needle = filter.trim().toLowerCase();
		return lines.filter(
			(l) => (streamFilter === 'all' || l.stream === streamFilter) && (!needle || l.line.toLowerCase().includes(needle))
		);
	});

	$effect(() => {
		void visible.length;
		if (autoscroll && viewport) viewport.scrollTop = viewport.scrollHeight;
	});
</script>

<div class="viewer">
	<div class="bar small">
		<span>
			{#if status === 'connecting'}{t('workloads.connecting')}{:else if status === 'streaming'}<Badge tone="success"
					>{t('workloads.streaming')}</Badge
				>{:else if status === 'ended'}<Badge>{t('workloads.ended')}</Badge>{:else if status === 'failed'}<Badge tone="danger"
					>{t('workloads.logFailed')}</Badge
				>{:else}<Badge>{t('workloads.stopped')}</Badge>{/if}
		</span>
		<span class="muted">
			{visible.length !== lines.length
				? tn('workloads.lineCountFiltered', lines.length, { visible: formatInteger(visible.length) })
				: tn('workloads.lineCount', lines.length)}{dropped ? tn('workloads.droppedLines', dropped) : ''}
		</span>
	</div>
	<!-- The scrollable log must be focusable to scroll it with the keyboard. -->
	<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
	<div class="log" bind:this={viewport} role="log" aria-live="off" tabindex="0">
		{#each visible as entry (entry.id)}
			<div class="line {entry.stream}">
				{#if showTimestamps}<span class="ts">{formatClock(entry.at, true)}</span>{/if}
				{#if showNode && entry.node}<span class="node">[{entry.node}]</span>{/if}
				<span class="text">{entry.line}</span>
				{#if entry.truncated}<span class="cut" title={t('workloads.truncatedTitle')}>{t('workloads.truncated')}</span>{/if}
			</div>
		{:else}
			<div class="empty">{status === 'connecting' ? t('workloads.waitingOutput') : t('workloads.noLogLines')}</div>
		{/each}
	</div>
	{#if error}
		<Notice tone="danger">{error}</Notice>
	{:else if end}
		<Notice tone={end.reason === 'eof' ? 'info' : 'danger'}>
			{end.reason === 'eof'
				? t('workloads.streamEnded')
				: end.error
					? t('workloads.streamEndedErrorDetail', { error: end.error })
					: t('workloads.streamEndedError')}
		</Notice>
	{/if}
</div>

<style>
	.viewer {
		display: flex;
		flex-direction: column;
		gap: 0.5rem;
		min-width: 0;
	}
	.bar {
		display: flex;
		justify-content: space-between;
		gap: 0.5rem;
		flex-wrap: wrap;
	}
	.log {
		font-family: var(--mono);
		font-size: 0.8rem;
		line-height: 1.45;
		background: #0d1117;
		color: #d1d7e0;
		border-radius: var(--radius);
		padding: 0.6rem 0;
		height: min(65vh, 42rem);
		overflow: auto;
	}
	.line {
		display: flex;
		gap: 0.75rem;
		padding: 0 0.75rem;
		white-space: pre-wrap;
		overflow-wrap: anywhere;
	}
	.line:hover {
		background: rgb(255 255 255 / 5%);
	}
	.stderr .text {
		color: #ff9b9b;
	}
	.ts {
		color: #7d8794;
		flex: none;
		user-select: none;
	}
	.node {
		color: #79c0ff;
		flex: none;
	}
	.text {
		flex: 1;
		min-width: 0;
	}
	.cut {
		flex: none;
		align-self: flex-start;
		color: #e3b341;
		font-size: 0.72rem;
		border: 1px solid currentColor;
		border-radius: 3px;
		padding: 0 0.3rem;
	}
	.empty {
		padding: 0 0.75rem;
		color: #7d8794;
	}
</style>
