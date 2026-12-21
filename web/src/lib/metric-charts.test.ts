import { describe, expect, it } from 'vitest';
import type { MetricSeries } from './api/types.ts';
import { chartLines, formatUnit, hostCharts, serviceCharts } from './metric-charts.ts';

const v = (n: number) => ({ avg: n, min: n, max: n, samples: 1 });

describe('metric charts', () => {
	it('adds one chart per disk mount', () => {
		const series: MetricSeries = {
			subject: 'host',
			resolution: 'raw',
			points: [{ at: 1, values: { 'disk_used_percent:/': v(1), 'disk_used_percent:/data': v(2) } }]
		};
		expect(hostCharts(series).map((c) => c.id)).toEqual(['cpu', 'memory', 'load', 'network', 'disk:/', 'disk:/data']);
		expect(hostCharts(null)).toHaveLength(4);
	});

	it('turns service counters into rates', () => {
		const series: MetricSeries = {
			subject: 'service:s',
			resolution: 'raw',
			points: [
				{ at: 0, values: { net_rx_bytes: v(0), net_tx_bytes: v(0) } },
				{ at: 2000, values: { net_rx_bytes: v(4096), net_tx_bytes: v(1024) } }
			]
		};
		const network = serviceCharts().find((c) => c.id === 'network');
		expect(network && chartLines(network, series)).toEqual([
			{ label: 'Received', points: [{ t: 0, v: null }, { t: 2000, v: 2048 }] },
			{ label: 'Sent', points: [{ t: 0, v: null }, { t: 2000, v: 512 }] }
		]);
	});

	it('formats by unit', () => {
		expect(formatUnit('percent', 5)).toBe('5.0%');
		expect(formatUnit('bytes', 2048)).toBe('2.0 KiB');
		expect(formatUnit('rate', 2048)).toBe('2.0 KiB/s');
		expect(formatUnit('number', 1.5)).toBe('1.50');
	});
});
