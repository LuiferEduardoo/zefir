// Pure helpers for the hand-rolled SVG charts: scales, ticks, paths, lookup.

export interface Point {
	/** Time (ms) or any x value. */
	t: number;
	/** Value; null leaves a gap in the line. */
	v: number | null;
}

export interface Scale {
	(value: number): number;
	domain: [number, number];
	range: [number, number];
	invert(pixel: number): number;
}

/** Linear scale mapping `domain` onto `range`. A flat domain maps to the range midpoint. */
export function linearScale(domain: [number, number], range: [number, number]): Scale {
	const [d0, d1] = domain;
	const [r0, r1] = range;
	const span = d1 - d0;
	const fn = ((value: number) => (span === 0 ? (r0 + r1) / 2 : r0 + ((value - d0) / span) * (r1 - r0))) as Scale;
	fn.domain = [d0, d1];
	fn.range = [r0, r1];
	fn.invert = (pixel: number) => (r1 === r0 ? d0 : d0 + ((pixel - r0) / (r1 - r0)) * span);
	return fn;
}

/** A "nice" step (1, 2, 2.5, 5 × 10^n) close to span / count. */
export function niceStep(span: number, count: number): number {
	if (!(span > 0) || !(count > 0)) return 1;
	const raw = span / count;
	const power = Math.pow(10, Math.floor(Math.log10(raw)));
	const fraction = raw / power;
	const nice = fraction <= 1 ? 1 : fraction <= 2 ? 2 : fraction <= 2.5 ? 2.5 : fraction <= 5 ? 5 : 10;
	return nice * power;
}

/** About `count` round ticks covering [min, max]. */
export function niceTicks(min: number, max: number, count = 5): number[] {
	if (!Number.isFinite(min) || !Number.isFinite(max)) return [];
	if (min === max) return [min];
	if (min > max) [min, max] = [max, min];
	const step = niceStep(max - min, count);
	const start = Math.ceil(min / step) * step;
	const ticks: number[] = [];
	for (let value = start; value <= max + step * 1e-9; value += step) {
		ticks.push(Number(value.toFixed(10)));
	}
	return ticks;
}

/** Extends [min, max] to round tick boundaries (y axes). */
export function niceDomain(min: number, max: number, count = 5): [number, number] {
	if (!Number.isFinite(min) || !Number.isFinite(max)) return [0, 1];
	if (min === max) return min === 0 ? [0, 1] : min > 0 ? [0, min * 2] : [min * 2, 0];
	const step = niceStep(max - min, count);
	return [Math.floor(min / step) * step, Math.ceil(max / step) * step];
}

const SECOND = 1000;
const MINUTE = 60 * SECOND;
const HOUR = 60 * MINUTE;
const DAY = 24 * HOUR;
const TIME_STEPS = [
	10 * SECOND,
	15 * SECOND,
	30 * SECOND,
	MINUTE,
	2 * MINUTE,
	5 * MINUTE,
	10 * MINUTE,
	15 * MINUTE,
	30 * MINUTE,
	HOUR,
	2 * HOUR,
	3 * HOUR,
	6 * HOUR,
	12 * HOUR,
	DAY,
	2 * DAY,
	7 * DAY
];

/**
 * Time ticks aligned to round local boundaries, about `count` of them.
 * `offsetMinutes` is the local timezone offset (as returned by
 * `Date#getTimezoneOffset`) so day/hour ticks land on local midnight/hours.
 */
export function timeTicks(from: number, to: number, count = 6, offsetMinutes = 0): number[] {
	if (!(to > from)) return [];
	const target = (to - from) / count;
	const step = TIME_STEPS.find((s) => s >= target) ?? TIME_STEPS[TIME_STEPS.length - 1];
	const offset = -offsetMinutes * MINUTE;
	const start = Math.ceil((from + offset) / step) * step - offset;
	const ticks: number[] = [];
	for (let t = start; t <= to; t += step) ticks.push(t);
	return ticks;
}

/** Label for a time tick: "HH:MM" within a day, "MM-DD HH:MM" beyond. */
export function formatTimeTick(t: number, span: number): string {
	const d = new Date(t);
	const hh = String(d.getHours()).padStart(2, '0');
	const mm = String(d.getMinutes()).padStart(2, '0');
	if (span <= 10 * MINUTE) return `${hh}:${mm}:${String(d.getSeconds()).padStart(2, '0')}`;
	if (span <= 1.5 * DAY) return `${hh}:${mm}`;
	return `${String(d.getMonth() + 1).padStart(2, '0')}-${String(d.getDate()).padStart(2, '0')} ${hh}:${mm}`;
}

/**
 * SVG path of a line. Null values, or gaps in time longer than `maxGap`,
 * break the line into separate segments.
 */
export function linePath(points: Point[], x: (t: number) => number, y: (v: number) => number, maxGap = Infinity): string {
	let d = '';
	let pen = false;
	let lastT = -Infinity;
	for (const p of points) {
		if (p.v === null || !Number.isFinite(p.v)) {
			pen = false;
			continue;
		}
		if (pen && p.t - lastT > maxGap) pen = false;
		d += `${pen ? 'L' : 'M'}${round(x(p.t))},${round(y(p.v))}`;
		pen = true;
		lastT = p.t;
	}
	return d;
}

/** SVG path of the area between a line and `baseline` (pixel y), per segment. */
export function areaPath(
	points: Point[],
	x: (t: number) => number,
	y: (v: number) => number,
	baseline: number,
	maxGap = Infinity
): string {
	let d = '';
	let segment: [number, number][] = [];
	let lastT = -Infinity;
	const flush = () => {
		if (segment.length > 0) {
			const [fx] = segment[0];
			const [lx] = segment[segment.length - 1];
			d += `M${fx},${round(baseline)}`;
			for (const [px, py] of segment) d += `L${px},${py}`;
			d += `L${lx},${round(baseline)}Z`;
		}
		segment = [];
	};
	for (const p of points) {
		if (p.v === null || !Number.isFinite(p.v)) {
			flush();
			continue;
		}
		if (segment.length && p.t - lastT > maxGap) flush();
		segment.push([round(x(p.t)), round(y(p.v))]);
		lastT = p.t;
	}
	flush();
	return d;
}

const round = (n: number) => Math.round(n * 100) / 100;

/** Index of the point whose `t` is closest to `t` (points sorted by t); -1 if empty. */
export function nearestIndex(points: readonly { t: number }[], t: number): number {
	if (points.length === 0) return -1;
	let lo = 0;
	let hi = points.length - 1;
	while (lo < hi) {
		const mid = (lo + hi) >> 1;
		if (points[mid].t < t) lo = mid + 1;
		else hi = mid;
	}
	if (lo > 0 && Math.abs(points[lo - 1].t - t) <= Math.abs(points[lo].t - t)) return lo - 1;
	return lo;
}

/** [min, max] of the non-null values of several series; null when there are none. */
export function extent(series: readonly (readonly Point[])[]): [number, number] | null {
	let min = Infinity;
	let max = -Infinity;
	for (const points of series) {
		for (const p of points) {
			if (p.v === null || !Number.isFinite(p.v)) continue;
			if (p.v < min) min = p.v;
			if (p.v > max) max = p.v;
		}
	}
	return min === Infinity ? null : [min, max];
}

/** Last non-null value of a series. */
export function lastValue(points: readonly Point[]): number | null {
	for (let i = points.length - 1; i >= 0; i--) {
		const v = points[i].v;
		if (v !== null && Number.isFinite(v)) return v;
	}
	return null;
}
