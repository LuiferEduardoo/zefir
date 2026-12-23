<script lang="ts">
	import type { MetricSeries } from '../../api/types.ts';
	import { t } from '../../i18n/i18n.svelte.ts';
	import { chartLines, formatUnit, type ChartSpec } from '../../metric-charts.ts';
	import { gapThreshold, RANGES, type RangePreset, type RangeQuery } from '../../metrics.ts';
	import Badge from '../atoms/Badge.svelte';
	import LineChart from './LineChart.svelte';

	interface Props {
		charts: readonly ChartSpec[];
		series: MetricSeries | null;
		query: RangeQuery;
		range: RangePreset;
		live: boolean;
		onRange: (range: RangePreset) => void;
	}

	let { charts, series, query, range, live, onRange }: Props = $props();
</script>

<div class="toolbar">
	<div class="ranges" role="group" aria-label={t('ops.metrics.timeRange')}>
		{#each RANGES as preset (preset.id)}
			<button aria-pressed={preset.id === range.id} onclick={() => onRange(preset)}>{preset.label}</button>
		{/each}
	</div>
	{#if live}
		<Badge tone="success">{t('ops.metrics.live')}</Badge>
	{:else}
		<Badge title={t('ops.metrics.rollupsTitle')}>{t('ops.metrics.rollups')}</Badge>
	{/if}
</div>

<div class="charts">
	{#each charts as chart (chart.id)}
		<div class="card">
			<LineChart
				title={chart.title}
				lines={chartLines(chart, series)}
				from={query.from}
				to={query.to}
				max={chart.max}
				maxGap={gapThreshold(query.resolution)}
				format={(v) => formatUnit(chart.unit, v)}
			/>
		</div>
	{/each}
</div>

<style>
	.toolbar {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 0.75rem;
	}
	.ranges {
		display: inline-flex;
		border: 1px solid var(--border);
		border-radius: var(--radius-sm);
		overflow: hidden;
	}
	.ranges button {
		font: inherit;
		font-size: 0.85rem;
		padding: 0.3rem 0.7rem;
		border: none;
		border-right: 1px solid var(--border);
		background: var(--surface);
		color: var(--text);
		cursor: pointer;
	}
	.ranges button:last-child {
		border-right: none;
	}
	.ranges button[aria-pressed='true'] {
		background: var(--accent);
		color: var(--accent-contrast);
	}
	.charts {
		display: grid;
		gap: 1rem;
		grid-template-columns: repeat(auto-fit, minmax(min(100%, 420px), 1fr));
	}
</style>
