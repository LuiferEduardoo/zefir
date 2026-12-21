// The live event stream (`GET /api/v1/events`), shared by every page.
//
// One `EventSource` is opened while the app shell is mounted. The browser
// reconnects by itself after transient errors; when it gives up (for example
// on a `401` or a restart of the server) we reconnect with a capped backoff.

import { API_BASE } from '../api/client.ts';
import { streams } from '../api/endpoints.ts';
import { parseLiveEvent } from '../api/sse.ts';
import { LIVE_EVENT_TYPES, type LiveEvent } from '../api/types.ts';

export type LiveStatus = 'idle' | 'connecting' | 'open' | 'closed';

/** The subset of `EventSource` used here (injectable for tests). */
export interface EventSourceLike {
	readonly readyState: number;
	onopen: ((this: EventSourceLike, ev: Event) => unknown) | null;
	onerror: ((this: EventSourceLike, ev: Event) => unknown) | null;
	addEventListener(type: string, listener: (ev: MessageEvent) => void): void;
	close(): void;
}

export interface LiveOptions {
	url?: string;
	createSource?: (url: string) => EventSourceLike;
	/** Called when the stream gave up, before scheduling a reconnect. */
	onClosed?: () => void;
	setTimer?: (fn: () => void, ms: number) => unknown;
	clearTimer?: (handle: unknown) => void;
}

const CLOSED = 2;
const MIN_BACKOFF = 1000;
const MAX_BACKOFF = 30_000;

export class LiveEvents {
	status = $state<LiveStatus>('idle');
	/** Time of the last received event (ms), or null. */
	lastEventAt = $state<number | null>(null);
	/** Events missed because this client fell behind (`lagged`). */
	skipped = $state(0);

	#source: EventSourceLike | null = null;
	#listeners = new Set<(event: LiveEvent) => void>();
	#timer: unknown = null;
	#backoff = MIN_BACKOFF;
	#options: Required<Omit<LiveOptions, 'onClosed'>> & Pick<LiveOptions, 'onClosed'>;

	constructor(options: LiveOptions = {}) {
		this.#options = {
			url: options.url ?? streams.events(API_BASE),
			createSource:
				options.createSource ??
				((url) => new EventSource(url, { withCredentials: true }) as unknown as EventSourceLike),
			onClosed: options.onClosed,
			setTimer: options.setTimer ?? ((fn, ms) => setTimeout(fn, ms)),
			clearTimer: options.clearTimer ?? ((handle) => clearTimeout(handle as ReturnType<typeof setTimeout>))
		};
	}

	/** Opens the stream (no-op when already open or connecting). */
	connect(): void {
		if (this.#source) return;
		this.#cancelTimer();
		this.status = 'connecting';
		const source = this.#options.createSource(this.#options.url);
		this.#source = source;
		source.onopen = () => {
			this.status = 'open';
			this.#backoff = MIN_BACKOFF;
		};
		source.onerror = () => {
			if (source.readyState === CLOSED) this.#closed();
			else this.status = 'connecting';
		};
		for (const type of LIVE_EVENT_TYPES) {
			source.addEventListener(type, (message) => {
				const event = parseLiveEvent(type, String(message.data));
				if (event) this.#dispatch(event);
			});
		}
	}

	/** Closes the stream and stops reconnecting. */
	disconnect(): void {
		this.#cancelTimer();
		this.#source?.close();
		this.#source = null;
		this.status = 'idle';
	}

	/** Registers a listener; returns its unsubscribe function. */
	subscribe(listener: (event: LiveEvent) => void): () => void {
		this.#listeners.add(listener);
		return () => this.#listeners.delete(listener);
	}

	#dispatch(event: LiveEvent): void {
		this.lastEventAt = Date.now();
		if (event.type === 'lagged') this.skipped += event.data.skipped;
		for (const listener of this.#listeners) {
			try {
				listener(event);
			} catch (error) {
				console.error('live event listener failed', error);
			}
		}
	}

	#closed(): void {
		this.#source?.close();
		this.#source = null;
		this.status = 'closed';
		this.#options.onClosed?.();
		const delay = this.#backoff;
		this.#backoff = Math.min(this.#backoff * 2, MAX_BACKOFF);
		this.#timer = this.#options.setTimer(() => {
			this.#timer = null;
			this.connect();
		}, delay);
	}

	#cancelTimer(): void {
		if (this.#timer !== null) this.#options.clearTimer(this.#timer);
		this.#timer = null;
	}
}

/** The app-wide stream; connected by the app shell. */
export const live = new LiveEvents();
