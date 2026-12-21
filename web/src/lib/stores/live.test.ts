import { describe, expect, it, vi } from 'vitest';
import { LiveEvents, type EventSourceLike } from './live.svelte.ts';

class FakeSource implements EventSourceLike {
	readyState = 0;
	onopen: EventSourceLike['onopen'] = null;
	onerror: EventSourceLike['onerror'] = null;
	listeners = new Map<string, (ev: MessageEvent) => void>();
	closed = false;

	constructor(readonly url: string) {}

	addEventListener(type: string, listener: (ev: MessageEvent) => void): void {
		this.listeners.set(type, listener);
	}

	close(): void {
		this.closed = true;
		this.readyState = 2;
	}

	emit(type: string, data: string): void {
		this.listeners.get(type)?.({ data } as MessageEvent);
	}

	open(): void {
		this.readyState = 1;
		this.onopen?.call(this, new Event('open'));
	}

	fail(closed: boolean): void {
		this.readyState = closed ? 2 : 0;
		this.onerror?.call(this, new Event('error'));
	}
}

function setup() {
	const sources: FakeSource[] = [];
	const timers: { fn: () => void; ms: number }[] = [];
	const onClosed = vi.fn();
	const live = new LiveEvents({
		url: '/api/v1/events',
		createSource: (url) => {
			const source = new FakeSource(url);
			sources.push(source);
			return source;
		},
		onClosed,
		setTimer: (fn, ms) => timers.push({ fn, ms }),
		clearTimer: () => {}
	});
	return { live, sources, timers, onClosed };
}

describe('LiveEvents', () => {
	it('tracks the connection status', () => {
		const { live, sources } = setup();
		expect(live.status).toBe('idle');
		live.connect();
		expect(live.status).toBe('connecting');
		sources[0].open();
		expect(live.status).toBe('open');
		sources[0].fail(false);
		expect(live.status).toBe('connecting');
		live.disconnect();
		expect(live.status).toBe('idle');
		expect(sources[0].closed).toBe(true);
	});

	it('dispatches parsed events and counts lagged ones', () => {
		const { live, sources } = setup();
		const seen: string[] = [];
		const unsubscribe = live.subscribe((event) => seen.push(event.type));
		live.connect();
		sources[0].emit('node_liveness', '{"node":"local","status":"lost","at":1}');
		sources[0].emit('alert', 'not json');
		sources[0].emit('lagged', '{"skipped":4}');
		unsubscribe();
		sources[0].emit('lagged', '{"skipped":1}');

		expect(seen).toEqual(['node_liveness', 'lagged']);
		expect(live.skipped).toBe(5);
		expect(live.lastEventAt).not.toBeNull();
	});

	it('reconnects with a growing backoff after the stream closes', () => {
		const { live, sources, timers, onClosed } = setup();
		live.connect();
		sources[0].fail(true);
		expect(live.status).toBe('closed');
		expect(onClosed).toHaveBeenCalledTimes(1);
		expect(timers[0].ms).toBe(1000);

		timers[0].fn();
		expect(sources).toHaveLength(2);
		sources[1].fail(true);
		expect(timers[1].ms).toBe(2000);

		timers[1].fn();
		sources[2].open();
		sources[2].fail(true);
		expect(timers[2].ms).toBe(1000);
	});
});
