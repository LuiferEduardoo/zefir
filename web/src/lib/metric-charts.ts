// Which charts to draw for host and service metrics (docs/monitoring.md).

import type { MetricSeries } from './api/types.ts';
import type { Point } from './charts/scale.ts';
import { formatBytes, formatNumber, formatPercent, formatRate } from './format.ts';
import { t } from './i18n/i18n.svelte.ts';
import { counterToRate, diskMounts, interfaceNames, metricNames, metricPoints } from './metrics.ts';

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

/**
 * Host charts (titles in the current language). Charts of series an older
 * agent does not report are left out; one chart per disk mount, and one per
 * network interface when there are several.
 */
export function hostCharts(series: MetricSeries | null): ChartSpec[] {
	const names = metricNames(series);
	const has = (metric: string) => names.includes(metric);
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
	if (has('cpu_user_percent'))
		charts.splice(1, 0, {
			id: 'cpu-modes',
			title: t('ops.chart.cpuModes'),
			unit: 'percent',
			max: 100,
			lines: [
				{ metric: 'cpu_user_percent', label: t('ops.chart.cpuUser') },
				{ metric: 'cpu_system_percent', label: t('ops.chart.cpuSystem') },
				{ metric: 'cpu_iowait_percent', label: t('ops.chart.cpuIowait') },
				{ metric: 'cpu_steal_percent', label: t('ops.chart.cpuSteal') }
			]
		});
	if (has('memory_cached_bytes'))
		charts.splice(charts.findIndex((c) => c.id === 'memory') + 1, 0, {
			id: 'memory-bytes',
			title: t('ops.chart.memorySwap'),
			unit: 'bytes',
			lines: [
				{ metric: 'memory_used_bytes', label: t('ops.chart.used') },
				{ metric: 'memory_cached_bytes', label: t('ops.chart.cached') },
				{ metric: 'swap_used_bytes', label: t('ops.chart.swapUsed') }
			]
		});
	const interfaces = interfaceNames(names);
	if (interfaces.length > 1)
		for (const name of interfaces)
			charts.push({
				id: `network:${name}`,
				title: t('ops.chart.networkInterface', { name }),
				unit: 'rate',
				lines: [
					{ metric: `net_rx_bytes_per_sec:${name}`, label: t('ops.chart.received') },
					{ metric: `net_tx_bytes_per_sec:${name}`, label: t('ops.chart.sent') }
				]
			});
	if (has('disk_read_bytes_per_sec'))
		charts.push({
			id: 'disk-io',
			title: t('ops.chart.diskIo'),
			unit: 'rate',
			lines: [
				{ metric: 'disk_read_bytes_per_sec', label: t('ops.chart.read') },
				{ metric: 'disk_write_bytes_per_sec', label: t('ops.chart.written') }
			]
		});
	if (has('processes'))
		charts.push({
			id: 'processes',
			title: t('ops.chart.processes'),
			unit: 'number',
			lines: [
				{ metric: 'processes', label: t('ops.chart.total') },
				{ metric: 'processes_running', label: t('ops.chart.running') }
			]
		});
	if (has('open_fds'))
		charts.push({
			id: 'fds',
			title: t('ops.chart.openFiles'),
			unit: 'number',
			lines: [{ metric: 'open_fds', label: t('ops.chart.open') }]
		});
	for (const mount of diskMounts(names)) {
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

/**
 * Service (container) charts (titles in the current language); the share of
 * the memory limit and the restarts only when the series has them.
 */
export function serviceCharts(series: MetricSeries | null = null): ChartSpec[] {
	const names = metricNames(series);
	const charts: ChartSpec[] = [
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
	if (names.includes('memory_limit_percent'))
		charts.splice(2, 0, {
			id: 'memory-limit',
			title: t('ops.chart.memoryOfLimit'),
			unit: 'percent',
			max: 100,
			lines: [{ metric: 'memory_limit_percent', label: t('ops.chart.usage') }]
		});
	if (names.includes('restarts'))
		charts.push({
			id: 'restarts',
			title: t('ops.chart.restarts'),
			unit: 'number',
			lines: [{ metric: 'restarts', label: t('ops.chart.restarts') }]
		});
	return charts;
}

/** The lines of a chart from a series. */
export function chartLines(spec: ChartSpec, series: MetricSeries | null): ChartLine[] {
	return spec.lines.map((line) => {
		const points = metricPoints(series, line.metric);
		return { label: line.label, points: line.counter ? counterToRate(points) : points };
	});
}
