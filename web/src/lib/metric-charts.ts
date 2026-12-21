// Which charts to draw for host and service metrics (docs/monitoring.md).

import type { MetricSeries } from './api/types.ts';
import type { Point } from './charts/scale.ts';
import { formatBytes, formatNumber, formatPercent, formatRate } from './format.ts';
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

/** Host charts; one per disk mount present in the series. */
export function hostCharts(series: MetricSeries | null): ChartSpec[] {
	const charts: ChartSpec[] = [
		{ id: 'cpu', title: 'CPU', unit: 'percent', max: 100, lines: [{ metric: 'cpu_percent', label: 'CPU' }] },
		{
			id: 'memory',
			title: 'Memory',
			unit: 'percent',
			max: 100,
			lines: [{ metric: 'memory_percent', label: 'Used' }]
		},
		{
			id: 'load',
			title: 'Load average',
			unit: 'number',
			lines: [
				{ metric: 'load_1', label: '1 min' },
				{ metric: 'load_5', label: '5 min' },
				{ metric: 'load_15', label: '15 min' }
			]
		},
		{
			id: 'network',
			title: 'Network',
			unit: 'rate',
			lines: [
				{ metric: 'net_rx_bytes_per_sec', label: 'Received' },
				{ metric: 'net_tx_bytes_per_sec', label: 'Sent' }
			]
		}
	];
	for (const mount of diskMounts(metricNames(series))) {
		charts.push({
			id: `disk:${mount}`,
			title: `Disk ${mount}`,
			unit: 'percent',
			max: 100,
			lines: [{ metric: `disk_used_percent:${mount}`, label: 'Used' }]
		});
	}
	return charts;
}

/** Service (container) charts. */
export function serviceCharts(): ChartSpec[] {
	return [
		{ id: 'cpu', title: 'CPU (% of one core)', unit: 'percent', lines: [{ metric: 'cpu_percent', label: 'CPU' }] },
		{
			id: 'memory',
			title: 'Memory',
			unit: 'bytes',
			lines: [
				{ metric: 'memory_usage_bytes', label: 'Usage' },
				{ metric: 'memory_limit_bytes', label: 'Limit' }
			]
		},
		{
			id: 'network',
			title: 'Network',
			unit: 'rate',
			lines: [
				{ metric: 'net_rx_bytes', label: 'Received', counter: true },
				{ metric: 'net_tx_bytes', label: 'Sent', counter: true }
			]
		},
		{
			id: 'block',
			title: 'Block I/O',
			unit: 'rate',
			lines: [
				{ metric: 'block_read_bytes', label: 'Read', counter: true },
				{ metric: 'block_write_bytes', label: 'Written', counter: true }
			]
		},
		{ id: 'pids', title: 'Processes', unit: 'number', lines: [{ metric: 'pids', label: 'PIDs' }] }
	];
}

/** The lines of a chart from a series. */
export function chartLines(spec: ChartSpec, series: MetricSeries | null): ChartLine[] {
	return spec.lines.map((line) => {
		const points = metricPoints(series, line.metric);
		return { label: line.label, points: line.counter ? counterToRate(points) : points };
	});
}
