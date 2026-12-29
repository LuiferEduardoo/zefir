<script lang="ts">
	import type { ComposeFinding } from '../../api/types.ts';
	import { codeParts, findingText } from '../../compose.ts';
	import { t, tv } from '../../i18n/i18n.svelte.ts';
	import Badge from '../atoms/Badge.svelte';
	import type { Tone } from '../atoms/tone.ts';

	interface Props {
		findings: readonly ComposeFinding[];
		/** Whether to name each finding's service (outside of its card). */
		showService?: boolean;
	}

	let { findings, showService = false }: Props = $props();

	const TONES: Record<ComposeFinding['level'], Tone> = { blocker: 'danger', warning: 'warning', note: 'neutral' };
</script>

<ul>
	{#each findings as finding, i (i)}
		<li>
			<Badge tone={TONES[finding.level]}>{tv('compose.level', finding.level)}</Badge>
			<span class="break">
				{#if showService && finding.service}<strong class="mono">{finding.service}</strong>:{/if}
				{#each codeParts(findingText(finding)) as part, j (j)}{#if part.code}<code>{part.text}</code>{:else}{part.text}{/if}{/each}
				{#if finding.line}<span class="muted small">({t('compose.line', { line: finding.line })})</span>{/if}
			</span>
		</li>
	{/each}
</ul>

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
		display: grid;
		grid-template-columns: auto minmax(0, 1fr);
		align-items: baseline;
		gap: 0.5rem;
		font-size: 0.9rem;
	}
	code {
		overflow-wrap: anywhere;
	}
</style>
