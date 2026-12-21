// Loads a metric series for a time range and extends raw ranges with live samples.

import type { MetricSeries } from './api/types.ts';
import { type MetricsQuery } from './api/endpoints.ts';
import { RANGES, isLiveRange, mergeLive, rangeQuery, type RangePreset, type RangeQuery } from './metrics.ts';

export class MetricsLoader {
	range = $state<RangePreset>(RANGES[0]);
	query = $state<RangeQuery>(rangeQuery(RANGES[0]));
	series = $state.raw<MetricSeries | null>(null);
	loading = $state(true);
	error = $state<unknown>(null);

	#fetch: (query: MetricsQuery) => Promise<MetricSeries>;
	#generation = 0;

	constructor(fetchSeries: (query: MetricsQuery) => Promise<MetricSeries>) {
		this.#fetch = fetchSeries;
	}

	get live(): boolean {
		return isLiveRange(this.query);
	}

	/** (Re)loads the current range ending now. */
	async load(range: RangePreset = this.range): Promise<void> {
		const generation = ++this.#generation;
		this.range = range;
		const query = rangeQuery(range);
		this.loading = true;
		try {
			const series = await this.#fetch(query);
			if (generation !== this.#generation) return;
			this.query = query;
			this.series = series;
			this.error = null;
		} catch (e) {
			if (generation === this.#generation) this.error = e;
		} finally {
			if (generation === this.#generation) this.loading = false;
		}
	}

	/** Appends a live sample (raw ranges only) and slides the window. */
	push(at: number, values: Record<string, number>): void {
		if (!this.live || !this.series) return;
		const span = this.query.to - this.query.from;
		const to = Math.max(this.query.to, at);
		this.query = { ...this.query, from: to - span, to };
		this.series = mergeLive(this.series, [{ at, values }], this.query.from);
	}
}
