<script lang="ts">
	import {
		areaPath,
		extent,
		formatTimeTick,
		lastValue,
		linePath,
		linearScale,
		nearestIndex,
		niceDomain,
		niceTicks,
		timeTicks
	} from '../../charts/scale.ts';
	import { formatTimestamp } from '../../format.ts';
	import { t } from '../../i18n/i18n.svelte.ts';
	import type { ChartLine } from '../../metric-charts.ts';

	interface Props {
		title: string;
		lines: readonly ChartLine[];
		from: number;
		to: number;
		format: (value: number | null) => string;
		/** Fixed y maximum (e.g. 100 for percentages). */
		max?: number;
		/** Longer gaps between points break the line. */
		maxGap?: number;
		height?: number;
	}

	let { title, lines, from, to, format, max, maxGap = Infinity, height = 180 }: Props = $props();

	const COLORS = ['var(--chart-1)', 'var(--chart-2)', 'var(--chart-3)', 'var(--chart-4)'];
	const M = { top: 10, right: 12, bottom: 22, left: 58 };

	let width = $state(600);
	let hoverT = $state<number | null>(null);

	const plotW = $derived(Math.max(10, width - M.left - M.right));
	const plotH = $derived(height - M.top - M.bottom);
	const x = $derived(linearScale([from, to], [M.left, M.left + plotW]));
	const yDomain = $derived.by((): [number, number] => {
		const e = extent(lines.map((l) => l.points));
		if (max !== undefined) return [0, Math.max(max, e?.[1] ?? 0)];
		return e ? niceDomain(Math.min(0, e[0]), e[1]) : [0, 1];
	});
	const y = $derived(linearScale(yDomain, [M.top + plotH, M.top]));
	const yTicks = $derived(niceTicks(yDomain[0], yDomain[1], 4));
	const xTicks = $derived(timeTicks(from, to, Math.max(2, Math.floor(plotW / 110)), new Date().getTimezoneOffset()));
	const hasData = $derived(lines.some((l) => l.points.some((p) => p.v !== null)));

	const hover = $derived.by(() => {
		if (hoverT === null) return null;
		const t = hoverT;
		const rows = lines.map((line, i) => {
			const index = nearestIndex(line.points, t);
			const point = index >= 0 ? line.points[index] : null;
			return { label: line.label, color: COLORS[i % COLORS.length], point };
		});
		const at = rows.find((r) => r.point)?.point?.t ?? null;
		return at === null ? null : { at, rows };
	});

	function move(event: PointerEvent) {
		const rect = (event.currentTarget as SVGElement).getBoundingClientRect();
		const px = event.clientX - rect.left;
		hoverT = px < M.left || px > M.left + plotW ? null : x.invert(px);
	}
</script>

<figure class="chart">
	<figcaption>
		<span class="title">{title}</span>
		<span class="legend">
			{#each lines as line, i (line.label)}
				<span class="key"
					><span class="swatch" style:background={COLORS[i % COLORS.length]}></span>{line.label}
					<strong>{format(lastValue(line.points))}</strong></span
				>
			{/each}
		</span>
	</figcaption>
	<div class="plot" bind:clientWidth={width}>
		<svg
			{width}
			{height}
			role="img"
			aria-label={t('ops.chart.ariaLabel', { title })}
			onpointermove={move}
			onpointerleave={() => (hoverT = null)}
		>
			{#each yTicks as tick (tick)}
				<line class="grid" x1={M.left} x2={M.left + plotW} y1={y(tick)} y2={y(tick)} />
				<text class="axis" x={M.left - 6} y={y(tick)} text-anchor="end" dominant-baseline="middle">{format(tick)}</text>
			{/each}
			{#each xTicks as tick (tick)}
				<text class="axis" x={x(tick)} y={height - 6} text-anchor="middle">{formatTimeTick(tick, to - from)}</text>
			{/each}
			{#each lines as line, i (line.label)}
				{#if i === 0 && lines.length === 1}
					<path
						d={areaPath(line.points, x, y, M.top + plotH, maxGap)}
						fill={COLORS[0]}
						fill-opacity="0.12"
						stroke="none"
					/>
				{/if}
				<path
					d={linePath(line.points, x, y, maxGap)}
					fill="none"
					stroke={COLORS[i % COLORS.length]}
					stroke-width="1.6"
					stroke-linejoin="round"
				/>
			{/each}
			{#if hover}
				<line class="cursor" x1={x(hover.at)} x2={x(hover.at)} y1={M.top} y2={M.top + plotH} />
				{#each hover.rows as row (row.label)}
					{#if row.point && row.point.v !== null}
						<circle cx={x(row.point.t)} cy={y(row.point.v)} r="3" fill={row.color} />
					{/if}
				{/each}
			{/if}
			{#if !hasData}
				<text class="axis" x={M.left + plotW / 2} y={M.top + plotH / 2} text-anchor="middle">{t('ops.chart.noData')}</text
				>
			{/if}
		</svg>
		{#if hover}
			<div class={['tip', { left: x(hover.at) > width / 2 }]} style:--x="{x(hover.at)}px">
				<div class="muted">{formatTimestamp(hover.at)}</div>
				{#each hover.rows as row (row.label)}
					<div><span class="swatch" style:background={row.color}></span>{row.label}: {format(row.point?.v ?? null)}</div>
				{/each}
			</div>
		{/if}
	</div>
</figure>

<style>
	.chart {
		margin: 0;
		display: flex;
		flex-direction: column;
		gap: 0.35rem;
		min-width: 0;
	}
	figcaption {
		display: flex;
		flex-wrap: wrap;
		justify-content: space-between;
		gap: 0.25rem 0.75rem;
		font-size: 0.85rem;
	}
	.title {
		font-weight: 600;
	}
	.legend {
		display: flex;
		flex-wrap: wrap;
		gap: 0.75rem;
		color: var(--text-muted);
	}
	.key {
		display: inline-flex;
		align-items: center;
		gap: 0.3rem;
	}
	.key strong {
		color: var(--text);
		font-weight: 600;
	}
	.swatch {
		display: inline-block;
		width: 0.65rem;
		height: 0.65rem;
		border-radius: 2px;
		margin-right: 0.25rem;
	}
	.plot {
		position: relative;
		width: 100%;
	}
	svg {
		display: block;
		touch-action: pan-y;
	}
	.grid {
		stroke: var(--grid);
		stroke-width: 1;
	}
	.axis {
		fill: var(--text-muted);
		font-size: 10.5px;
	}
	.cursor {
		stroke: var(--text-muted);
		stroke-dasharray: 3 3;
	}
	.tip {
		position: absolute;
		top: 0.25rem;
		left: calc(var(--x) + 10px);
		background: var(--surface);
		border: 1px solid var(--border);
		border-radius: var(--radius-sm);
		box-shadow: var(--shadow);
		padding: 0.35rem 0.5rem;
		font-size: 0.78rem;
		pointer-events: none;
		white-space: nowrap;
	}
	.tip.left {
		left: auto;
		right: calc(100% - var(--x) + 10px);
	}
</style>
