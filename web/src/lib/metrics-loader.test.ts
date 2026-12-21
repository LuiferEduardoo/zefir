import { describe, expect, it } from 'vitest';
import type { MetricSeries } from './api/types.ts';
import { MetricsLoader } from './metrics-loader.svelte.ts';
import { RANGES } from './metrics.ts';

const empty = (resolution: 'raw' | '1m'): MetricSeries => ({ subject: 'host', resolution, points: [] });

describe('MetricsLoader', () => {
	it('loads a range and appends live samples to raw ranges', async () => {
		const loader = new MetricsLoader(async (q) => empty(q.resolution ?? 'raw'));
		await loader.load();
		expect(loader.loading).toBe(false);
		const at = loader.query.to + 5000;
		loader.push(at, { cpu_percent: 3 });
		expect(loader.series?.points.map((p) => p.at)).toEqual([at]);
		expect(loader.query.to).toBe(at);
	});

	it('ignores live samples on rollup ranges', async () => {
		const loader = new MetricsLoader(async (q) => empty(q.resolution ?? 'raw'));
		await loader.load(RANGES[3]);
		loader.push(Date.now() + 1000, { cpu_percent: 3 });
		expect(loader.series?.points).toEqual([]);
	});

	it('keeps the latest request when ranges change quickly', async () => {
		const resolvers: ((s: MetricSeries) => void)[] = [];
		const loader = new MetricsLoader(() => new Promise((resolve) => resolvers.push(resolve)));
		const first = loader.load(RANGES[0]);
		const second = loader.load(RANGES[3]);
		resolvers[1](empty('1m'));
		resolvers[0]({ ...empty('raw'), subject: 'stale' });
		await Promise.all([first, second]);
		expect(loader.series?.resolution).toBe('1m');
		expect(loader.range.id).toBe('24h');
	});

	it('records errors', async () => {
		const loader = new MetricsLoader(async () => {
			throw new Error('down');
		});
		await loader.load();
		expect(loader.error).toBeInstanceOf(Error);
	});
});
