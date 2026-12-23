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

	it('adds the finer host charts the agent reports', () => {
		const series: MetricSeries = {
			subject: 'host',
			resolution: 'raw',
			points: [
				{
					at: 1,
					values: {
						cpu_user_percent: v(10),
						memory_cached_bytes: v(1),
						'net_rx_bytes_per_sec:eth0': v(1),
						'net_rx_bytes_per_sec:eth1': v(1),
						disk_read_bytes_per_sec: v(1),
						processes: v(100),
						open_fds: v(9),
						'disk_used_percent:/': v(1)
					}
				}
			]
		};
		expect(hostCharts(series).map((c) => c.id)).toEqual([
			'cpu',
			'cpu-modes',
			'memory',
			'memory-bytes',
			'load',
			'network',
			'network:eth0',
			'network:eth1',
			'disk-io',
			'processes',
			'fds',
			'disk:/'
		]);
		const one: MetricSeries = { ...series, points: [{ at: 1, values: { 'net_rx_bytes_per_sec:eth0': v(1) } }] };
		expect(hostCharts(one).map((c) => c.id)).toEqual(['cpu', 'memory', 'load', 'network']);
	});

	it('adds the share of the memory limit and restarts when reported', () => {
		expect(serviceCharts().map((c) => c.id)).toEqual(['cpu', 'memory', 'network', 'block', 'pids']);
		const series: MetricSeries = {
			subject: 'service:s',
			resolution: 'raw',
			points: [{ at: 1, values: { memory_limit_percent: v(25), restarts: v(2) } }]
		};
		expect(serviceCharts(series).map((c) => c.id)).toEqual([
			'cpu',
			'memory',
			'memory-limit',
			'network',
			'block',
			'pids',
			'restarts'
		]);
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
