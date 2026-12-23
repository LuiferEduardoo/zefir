<script lang="ts">
	import type { BuildLogStatus } from '../../build-log.svelte.ts';
	import { t, tn } from '../../i18n/i18n.svelte.ts';
	import Badge from '../atoms/Badge.svelte';
	import Notice from '../molecules/Notice.svelte';

	interface Props {
		lines: readonly string[];
		status: BuildLogStatus;
		error: string | null;
	}

	let { lines, status, error }: Props = $props();

	let viewport = $state<HTMLDivElement | null>(null);
	/** Follow new lines until the user scrolls up. */
	let follow = $state(true);

	$effect(() => {
		void lines.length;
		if (follow && viewport) viewport.scrollTop = viewport.scrollHeight;
	});

	function onScroll() {
		if (!viewport) return;
		follow = viewport.scrollHeight - viewport.scrollTop - viewport.clientHeight < 24;
	}
</script>

<div class="viewer">
	<div class="bar small">
		<span>
			{#if status === 'streaming'}<Badge tone="success">{t('git.logLive')}</Badge>{:else if status === 'failed'}<Badge
					tone="danger">{t('workloads.logFailed')}</Badge
				>{:else if status === 'ended'}<Badge>{t('git.logEnded')}</Badge>{:else}{t('workloads.connecting')}{/if}
		</span>
		<span class="muted">{tn('workloads.lineCount', lines.length)}</span>
	</div>
	<!-- The scrollable log must be focusable to scroll it with the keyboard. -->
	<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
	<div class="log" bind:this={viewport} onscroll={onScroll} role="log" aria-live="off" tabindex="0">
		{#each lines as line, i (i)}
			<div class="line">{line}</div>
		{:else}
			<div class="empty">{status === 'connecting' || status === 'streaming' ? t('git.logWaiting') : t('git.logEmpty')}</div>
		{/each}
	</div>
	{#if error}<Notice tone="danger">{t('git.logStreamFailed', { error })}</Notice>{/if}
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
		padding: 0 0.75rem;
		white-space: pre-wrap;
		overflow-wrap: anywhere;
	}
	.line:hover {
		background: rgb(255 255 255 / 5%);
	}
	.empty {
		padding: 0 0.75rem;
		color: #7d8794;
	}
</style>
