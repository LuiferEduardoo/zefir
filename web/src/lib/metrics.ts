// Metric series helpers: API series → chart points, live merging, ranges.

import type { Point } from './charts/scale.ts';
import type { MetricSeries } from './api/types.ts';

export const MINUTE = 60_000;
export const HOUR = 60 * MINUTE;

export interface RangePreset {
	id: string;
	label: string;
	ms: number;
}

export const RANGES: readonly RangePreset[] = [
	{ id: '15m', label: '15m', ms: 15 * MINUTE },
	{ id: '1h', label: '1h', ms: HOUR },
	{ id: '6h', label: '6h', ms: 6 * HOUR },
	{ id: '24h', label: '24h', ms: 24 * HOUR },
	{ id: '7d', label: '7d', ms: 7 * 24 * HOUR }
];

export interface RangeQuery {
	from: number;
	to: number;
	resolution: 'raw' | '1m';
}

/** Query for a preset ending now: ranges longer than 1 h use 1-minute rollups. */
export function rangeQuery(preset: RangePreset, now: number = Date.now()): RangeQuery {
	return { from: now - preset.ms, to: now, resolution: preset.ms > HOUR ? '1m' : 'raw' };
}

/** Raw ranges are extended with live SSE samples; rollup ranges are re-fetched. */
export const isLiveRange = (query: RangeQuery): boolean => query.resolution === 'raw';

/** One metric of a series as chart points (average of each point). */
export function metricPoints(series: MetricSeries | null | undefined, name: string): Point[] {
	if (!series) return [];
	const points: Point[] = [];
	for (const p of series.points) {
		const value = p.values[name];
		points.push({ t: p.at, v: value ? value.avg : null });
	}
	return points;
}

/** Metric names present in a series (union over all points), sorted. */
export function metricNames(series: MetricSeries | null | undefined): string[] {
	const names = new Set<string>();
	for (const p of series?.points ?? []) for (const key of Object.keys(p.values)) names.add(key);
	return [...names].sort();
}

/** Network interfaces reported in a series (`net_rx_bytes_per_sec:<name>`), sorted. */
export function interfaceNames(names: Iterable<string>): string[] {
	const prefix = 'net_rx_bytes_per_sec:';
	const found: string[] = [];
	for (const name of names) if (name.startsWith(prefix)) found.push(name.slice(prefix.length));
	return found.sort();
}

/** Disk mounts reported in a series (`disk_used_percent:<mount>`). */
export function diskMounts(names: Iterable<string>): string[] {
	const mounts: string[] = [];
	for (const name of names) {
		if (name.startsWith('disk_used_percent:')) mounts.push(name.slice('disk_used_percent:'.length));
	}
	return mounts.sort();
}

/** A sample from the live `metrics` event: metric name → value. */
export interface LiveSample {
	at: number;
	values: Record<string, number>;
}

/**
 * Appends live samples newer than the series' last point and drops points
 * older than `from`. Returns a new series (the input is not modified).
 */
export function mergeLive(series: MetricSeries, samples: readonly LiveSample[], from: number): MetricSeries {
	const last = series.points.length ? series.points[series.points.length - 1].at : -Infinity;
	const extra = samples
		.filter((s) => s.at > last)
		.map((s) => ({
			at: s.at,
			values: Object.fromEntries(
				Object.entries(s.values).map(([k, v]) => [k, { avg: v, min: v, max: v, samples: 1 }])
			)
		}));
	const points = [...series.points, ...extra].filter((p) => p.at >= from);
	return { ...series, points };
}

/**
 * Converts a cumulative counter (bytes since container start) into a
 * per-second rate. Counter resets (a smaller value) and gaps yield null.
 */
export function counterToRate(points: readonly Point[]): Point[] {
	const out: Point[] = [];
	for (let i = 0; i < points.length; i++) {
		const cur = points[i];
		const prev = points[i - 1];
		if (!prev || cur.v === null || prev.v === null || cur.t <= prev.t || cur.v < prev.v) {
			out.push({ t: cur.t, v: null });
			continue;
		}
		out.push({ t: cur.t, v: ((cur.v - prev.v) * 1000) / (cur.t - prev.t) });
	}
	return out;
}

/** Expected spacing of points; longer gaps break chart lines. */
export function gapThreshold(resolution: 'raw' | '1m'): number {
	return resolution === '1m' ? 3 * MINUTE : 30_000;
}
