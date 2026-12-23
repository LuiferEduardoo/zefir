import { describe, expect, it } from 'vitest';
import type { MetricSeries } from './api/types.ts';
import {
	HOUR,
	MINUTE,
	RANGES,
	counterToRate,
	diskMounts,
	interfaceNames,
	gapThreshold,
	isLiveRange,
	mergeLive,
	metricNames,
	metricPoints,
	rangeQuery
} from './metrics.ts';

const v = (n: number) => ({ avg: n, min: n, max: n, samples: 1 });

const series: MetricSeries = {
	subject: 'host',
	resolution: 'raw',
	points: [
		{ at: 1000, values: { cpu_percent: v(10), 'disk_used_percent:/': v(50) } },
		{ at: 2000, values: { cpu_percent: v(20), mem_used_bytes: v(5) } }
	]
};

describe('metrics', () => {
	it('builds range queries with rollups beyond an hour', () => {
		const now = 10 * HOUR;
		expect(rangeQuery(RANGES[0], now)).toEqual({ from: now - 15 * MINUTE, to: now, resolution: 'raw' });
		expect(rangeQuery(RANGES[1], now).resolution).toBe('raw');
		const day = rangeQuery(RANGES[3], now);
		expect(day.resolution).toBe('1m');
		expect(isLiveRange(day)).toBe(false);
	});

	it('extracts points and names', () => {
		expect(metricPoints(series, 'cpu_percent')).toEqual([
			{ t: 1000, v: 10 },
			{ t: 2000, v: 20 }
		]);
		expect(metricPoints(series, 'mem_used_bytes')).toEqual([
			{ t: 1000, v: null },
			{ t: 2000, v: 5 }
		]);
		expect(metricPoints(null, 'x')).toEqual([]);
		expect(metricNames(series)).toEqual(['cpu_percent', 'disk_used_percent:/', 'mem_used_bytes']);
		expect(diskMounts(metricNames(series))).toEqual(['/']);
	});

	it('merges newer live samples and trims old points', () => {
		const merged = mergeLive(
			series,
			[
				{ at: 2000, values: { cpu_percent: 99 } },
				{ at: 3000, values: { cpu_percent: 30 } }
			],
			1500
		);
		expect(merged.points.map((p) => p.at)).toEqual([2000, 3000]);
		expect(merged.points[1].values.cpu_percent).toEqual(v(30));
		expect(series.points).toHaveLength(2);
	});

	it('converts counters to rates, breaking on resets', () => {
		expect(
			counterToRate([
				{ t: 0, v: 0 },
				{ t: 1000, v: 2048 },
				{ t: 3000, v: 4096 },
				{ t: 4000, v: 10 },
				{ t: 5000, v: null }
			])
		).toEqual([
			{ t: 0, v: null },
			{ t: 1000, v: 2048 },
			{ t: 3000, v: 1024 },
			{ t: 4000, v: null },
			{ t: 5000, v: null }
		]);
	});

	it('uses a wider gap threshold for rollups', () => {
		expect(gapThreshold('1m')).toBeGreaterThan(gapThreshold('raw'));
	});

	it('lists the network interfaces of a series', () => {
		expect(interfaceNames(['net_rx_bytes_per_sec', 'net_rx_bytes_per_sec:ens3', 'net_tx_bytes_per_sec:ens3', 'net_rx_bytes_per_sec:eth0'])).toEqual(['ens3', 'eth0']);
	});
});
