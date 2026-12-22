<script lang="ts">
	import { formatPercent } from '../../format.ts';
	import { usageTone } from '../../nodes.ts';

	interface Props {
		/** 0-100, or null when unknown. */
		percent: number | null;
		label: string;
		title?: string;
	}

	let { percent, label, title }: Props = $props();

	const width = $derived(percent === null ? 0 : Math.min(100, Math.max(0, percent)));
</script>

<span class="meter {usageTone(percent)}" title={title ?? `${label}: ${formatPercent(percent)}`}>
	<span class="bar" aria-hidden="true"><span class="fill" style="width: {width}%"></span></span>
	<span class="value small">{formatPercent(percent, 0)}</span>
	<span class="sr-only">{label}</span>
</span>

<style>
	.meter {
		display: inline-flex;
		align-items: center;
		gap: 0.4rem;
		white-space: nowrap;
	}
	.bar {
		display: inline-block;
		width: 3.5rem;
		height: 0.4rem;
		border-radius: 999px;
		background: var(--surface-2);
		overflow: hidden;
	}
	.fill {
		display: block;
		height: 100%;
		background: var(--text-muted);
	}
	.success .fill {
		background: var(--success);
	}
	.warning .fill {
		background: var(--warning);
	}
	.danger .fill {
		background: var(--danger);
	}
</style>
