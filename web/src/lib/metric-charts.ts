// Which charts to draw for host and service metrics (docs/monitoring.md).

import type { MetricSeries } from './api/types.ts';
import type { Point } from './charts/scale.ts';
import { formatBytes, formatNumber, formatPercent, formatRate } from './format.ts';
import { t } from './i18n/i18n.svelte.ts';
import { counterToRate, diskMounts, metricNames, metricPoints } from './metrics.ts';

export type Unit = 'percent' | 'bytes' | 'rate' | 'number';

export interface ChartLineSpec {
	metric: string;
	label: string;
	/** Cumulative counters are drawn as per-second rates. */
	counter?: boolean;
}

export interface ChartSpec {
	id: string;
	title: string;
	unit: Unit;
	lines: ChartLineSpec[];
	/** Fixed upper bound of the y axis (percent charts). */
	max?: number;
}

export interface ChartLine {
	label: string;
	points: Point[];
}

export const formatUnit = (unit: Unit, value: number | null): string =>
	unit === 'percent'
		? formatPercent(value)
		: unit === 'bytes'
			? formatBytes(value)
			: unit === 'rate'
				? formatRate(value)
				: formatNumber(value);

/** Host charts; one per disk mount present in the series (titles in the current language). */
export function hostCharts(series: MetricSeries | null): ChartSpec[] {
	const charts: ChartSpec[] = [
		{ id: 'cpu', title: t('ops.cpu'), unit: 'percent', max: 100, lines: [{ metric: 'cpu_percent', label: t('ops.cpu') }] },
		{
			id: 'memory',
			title: t('ops.memory'),
			unit: 'percent',
			max: 100,
			lines: [{ metric: 'memory_percent', label: t('ops.chart.used') }]
		},
		{
			id: 'load',
			title: t('ops.chart.loadAverage'),
			unit: 'number',
			lines: [
				{ metric: 'load_1', label: '1 min' },
				{ metric: 'load_5', label: '5 min' },
				{ metric: 'load_15', label: '15 min' }
			]
		},
		{
			id: 'network',
			title: t('ops.chart.network'),
			unit: 'rate',
			lines: [
				{ metric: 'net_rx_bytes_per_sec', label: t('ops.chart.received') },
				{ metric: 'net_tx_bytes_per_sec', label: t('ops.chart.sent') }
			]
		}
	];
	for (const mount of diskMounts(metricNames(series))) {
		charts.push({
			id: `disk:${mount}`,
			title: t('ops.chart.diskMount', { mount }),
			unit: 'percent',
			max: 100,
			lines: [{ metric: `disk_used_percent:${mount}`, label: t('ops.chart.used') }]
		});
	}
	return charts;
}

/** Service (container) charts (titles in the current language). */
export function serviceCharts(): ChartSpec[] {
	return [
		{
			id: 'cpu',
			title: t('ops.chart.cpuOneCore'),
			unit: 'percent',
			lines: [{ metric: 'cpu_percent', label: t('ops.cpu') }]
		},
		{
			id: 'memory',
			title: t('ops.memory'),
			unit: 'bytes',
			lines: [
				{ metric: 'memory_usage_bytes', label: t('ops.chart.usage') },
				{ metric: 'memory_limit_bytes', label: t('ops.chart.limit') }
			]
		},
		{
			id: 'network',
			title: t('ops.chart.network'),
			unit: 'rate',
			lines: [
				{ metric: 'net_rx_bytes', label: t('ops.chart.received'), counter: true },
				{ metric: 'net_tx_bytes', label: t('ops.chart.sent'), counter: true }
			]
		},
		{
			id: 'block',
			title: t('ops.chart.blockIo'),
			unit: 'rate',
			lines: [
				{ metric: 'block_read_bytes', label: t('ops.chart.read'), counter: true },
				{ metric: 'block_write_bytes', label: t('ops.chart.written'), counter: true }
			]
		},
		{ id: 'pids', title: t('ops.chart.processes'), unit: 'number', lines: [{ metric: 'pids', label: 'PIDs' }] }
	];
}

/** The lines of a chart from a series. */
export function chartLines(spec: ChartSpec, series: MetricSeries | null): ChartLine[] {
	return spec.lines.map((line) => {
		const points = metricPoints(series, line.metric);
		return { label: line.label, points: line.counter ? counterToRate(points) : points };
	});
}
