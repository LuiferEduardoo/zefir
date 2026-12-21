import { describe, expect, it } from 'vitest';
import {
	areaPath,
	extent,
	formatTimeTick,
	lastValue,
	linePath,
	linearScale,
	nearestIndex,
	niceDomain,
	niceStep,
	niceTicks,
	timeTicks
} from './scale.ts';

describe('linearScale', () => {
	it('maps and inverts', () => {
		const s = linearScale([0, 100], [0, 200]);
		expect(s(50)).toBe(100);
		expect(s.invert(100)).toBe(50);
	});

	it('maps a flat domain to the middle', () => {
		expect(linearScale([5, 5], [0, 10])(5)).toBe(5);
	});
});

describe('ticks', () => {
	it('picks nice steps', () => {
		expect(niceStep(100, 5)).toBe(20);
		expect(niceStep(10, 4)).toBe(2.5);
		expect(niceStep(0, 5)).toBe(1);
	});

	it('covers the domain with round ticks', () => {
		expect(niceTicks(0, 100)).toEqual([0, 20, 40, 60, 80, 100]);
		expect(niceTicks(0.1, 0.5, 4)).toEqual([0.1, 0.2, 0.3, 0.4, 0.5]);
		expect(niceTicks(3, 3)).toEqual([3]);
		expect(niceDomain(3, 97)).toEqual([0, 100]);
		expect(niceDomain(0, 0)).toEqual([0, 1]);
		expect(niceDomain(4, 4)).toEqual([0, 8]);
	});

	it('aligns time ticks to round boundaries', () => {
		const ticks = timeTicks(61_000, 61_000 + 15 * 60_000, 6, 0);
		expect(ticks[0] % (2 * 60_000) === 0 || ticks[0] % (5 * 60_000) === 0).toBe(true);
		for (let i = 1; i < ticks.length; i++) expect(ticks[i] - ticks[i - 1]).toBe(ticks[1] - ticks[0]);
		expect(timeTicks(10, 5)).toEqual([]);
	});

	it('labels ticks by span', () => {
		const t = new Date(2026, 0, 2, 3, 4, 5).getTime();
		expect(formatTimeTick(t, 5 * 60_000)).toBe('03:04:05');
		expect(formatTimeTick(t, 3_600_000)).toBe('03:04');
		expect(formatTimeTick(t, 7 * 86_400_000)).toBe('01-02 03:04');
	});
});

describe('paths', () => {
	const id = (n: number) => n;

	it('breaks lines on nulls and gaps', () => {
		const points = [
			{ t: 0, v: 1 },
			{ t: 1, v: 2 },
			{ t: 2, v: null },
			{ t: 3, v: 4 },
			{ t: 10, v: 5 }
		];
		expect(linePath(points, id, id)).toBe('M0,1L1,2M3,4L10,5');
		expect(linePath(points, id, id, 5)).toBe('M0,1L1,2M3,4M10,5');
	});

	it('closes areas per segment', () => {
		expect(areaPath([{ t: 0, v: 1 }, { t: 1, v: 2 }], id, id, 10)).toBe('M0,10L0,1L1,2L1,10Z');
		expect(areaPath([], id, id, 10)).toBe('');
	});
});

describe('lookup', () => {
	const points = [{ t: 0 }, { t: 10 }, { t: 20 }];

	it('finds the nearest point', () => {
		expect(nearestIndex(points, 4)).toBe(0);
		expect(nearestIndex(points, 6)).toBe(1);
		expect(nearestIndex(points, 99)).toBe(2);
		expect(nearestIndex([], 1)).toBe(-1);
	});

	it('computes extents and last values', () => {
		const a = [
			{ t: 0, v: 3 },
			{ t: 1, v: null }
		];
		const b = [{ t: 0, v: -1 }];
		expect(extent([a, b])).toEqual([-1, 3]);
		expect(extent([[{ t: 0, v: null }]])).toBeNull();
		expect(lastValue(a)).toBe(3);
		expect(lastValue([])).toBeNull();
	});
});
