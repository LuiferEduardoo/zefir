// The live log of one build (`GET /builds/{id}/logs`, Server-Sent Events):
// the stored lines, then new ones while the build runs, then one `end` event.

import { ApiError, errorMessage } from './api/client.ts';
import { streamSse, type SseMessage } from './api/sse-stream.ts';
import type { BuildLogEnd } from './api/types.ts';
import { parseBuildEnd, parseBuildLine } from './builds.ts';

export type BuildLogStatus = 'idle' | 'connecting' | 'streaming' | 'ended' | 'failed';

export interface BuildLogOptions {
	/** Lines kept in memory; older ones are dropped (the server keeps 1 MiB). */
	max?: number;
	stream?: typeof streamSse;
	/** Called on 401 (the session expired). */
	onUnauthorized?: () => void;
	/** Called once with the `end` event. */
	onEnd?: (end: BuildLogEnd) => void;
}

export class BuildLog {
	lines = $state.raw<string[]>([]);
	status = $state<BuildLogStatus>('idle');
	end = $state<BuildLogEnd | null>(null);
	error = $state<string | null>(null);

	#max: number;
	#stream: typeof streamSse;
	#options: BuildLogOptions;
	#controller: AbortController | null = null;
	#pending: string[] = [];
	#timer: ReturnType<typeof setTimeout> | null = null;

	constructor(options: BuildLogOptions = {}) {
		this.#max = options.max ?? 20_000;
		this.#stream = options.stream ?? streamSse;
		this.#options = options;
	}

	/** Follows `url` until the stream ends; replaces a running one. */
	async start(url: string): Promise<void> {
		this.stop();
		const controller = new AbortController();
		this.#controller = controller;
		this.lines = [];
		this.status = 'connecting';
		this.end = null;
		this.error = null;
		try {
			await this.#stream(url, (message) => this.#onMessage(message), {
				signal: controller.signal,
				onOpen: () => {
					if (this.#controller === controller) this.status = 'streaming';
				}
			});
			if (this.#controller !== controller) return;
			this.#flush();
			this.status = 'ended';
		} catch (e) {
			if (this.#controller !== controller || controller.signal.aborted) return;
			this.#flush();
			if (e instanceof ApiError && e.status === 401) this.#options.onUnauthorized?.();
			this.status = 'failed';
			this.error = errorMessage(e);
		} finally {
			if (this.#controller === controller) this.#controller = null;
		}
	}

	stop(): void {
		if (!this.#controller) return;
		this.#controller.abort();
		this.#controller = null;
		this.#flush();
		if (this.status === 'connecting' || this.status === 'streaming') this.status = 'idle';
	}

	#onMessage(message: SseMessage): void {
		if (message.event === 'log') {
			const line = parseBuildLine(message.data);
			if (line === null) return;
			this.#pending.push(line);
			this.#timer ??= setTimeout(() => this.#flush(), 100);
		} else if (message.event === 'end') {
			this.#flush();
			this.end = parseBuildEnd(message.data);
			this.#options.onEnd?.(this.end);
		}
	}

	#flush(): void {
		if (this.#timer) clearTimeout(this.#timer);
		this.#timer = null;
		if (!this.#pending.length) return;
		const all = this.lines.concat(this.#pending);
		this.#pending = [];
		this.lines = all.length > this.#max ? all.slice(all.length - this.#max) : all;
	}
}
