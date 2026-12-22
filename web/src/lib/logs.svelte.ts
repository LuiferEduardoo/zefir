// A live log stream of one service (`GET …/logs`, Server-Sent Events).

import { ApiError, errorMessage } from './api/client.ts';
import { parseLogEnd, parseLogLine } from './api/sse.ts';
import { streamSse, type SseMessage } from './api/sse-stream.ts';
import type { LogEnd } from './api/types.ts';

/** The server truncates lines longer than 16 KiB and appends `…`. */
export const MAX_LINE_BYTES = 16 * 1024;

export interface LogEntry {
	id: number;
	/** The node that produced it, in merged streams. */
	node: string | null;
	stream: 'stdout' | 'stderr';
	line: string;
	at: number | null;
	truncated: boolean;
}

export type LogStatus = 'idle' | 'connecting' | 'streaming' | 'ended' | 'failed';

const encoder = new TextEncoder();

/** Whether a line was cut by the server's 16 KiB limit. */
export function isTruncated(line: string): boolean {
	return line.endsWith('…') && encoder.encode(line).length >= MAX_LINE_BYTES;
}

/** A user-facing explanation of a failed log request. */
export function logErrorMessage(error: unknown): string {
	if (error instanceof ApiError) {
		// 503 is also "no agent attached": only the stream limit gets the advice.
		if (error.status === 503 && /too many log streams/i.test(error.message))
			return 'Too many log streams are open on the server (at most 32). Close another log view and retry.';
		// A 409 naming a node: revoked, or not one of the service's nodes (`?node=`).
		if (error.status === 409 && /\bnode\b/i.test(error.message)) return error.message;
		if (error.status === 409) return 'This service has never been deployed: there is no container to read logs from.';
		if (error.status === 404) return 'Unknown service.';
	}
	return errorMessage(error);
}

export interface LogSessionOptions {
	/** Lines kept in memory; older ones are dropped. */
	max?: number;
	stream?: typeof streamSse;
	/** Called on 401 (the session expired). */
	onUnauthorized?: () => void;
	flushMs?: number;
}

export class LogSession {
	lines = $state.raw<LogEntry[]>([]);
	status = $state<LogStatus>('idle');
	end = $state<LogEnd | null>(null);
	error = $state<string | null>(null);
	/** Lines dropped from the top because of `max`. */
	dropped = $state(0);

	#max: number;
	#stream: typeof streamSse;
	#onUnauthorized?: () => void;
	#flushMs: number;
	#controller: AbortController | null = null;
	#pending: LogEntry[] = [];
	#timer: ReturnType<typeof setTimeout> | null = null;
	#nextId = 1;

	constructor(options: LogSessionOptions = {}) {
		this.#max = options.max ?? 5000;
		this.#stream = options.stream ?? streamSse;
		this.#onUnauthorized = options.onUnauthorized;
		this.#flushMs = options.flushMs ?? 100;
	}

	get active(): boolean {
		return this.status === 'connecting' || this.status === 'streaming';
	}

	/** Opens `url`, replacing a running stream. Resolves when the stream ends. */
	async start(url: string): Promise<void> {
		this.stop();
		const controller = new AbortController();
		this.#controller = controller;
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
			// A stream closed without an `end` event (server shutdown, proxy).
			this.end ??= { reason: 'eof' };
		} catch (e) {
			if (this.#controller !== controller || controller.signal.aborted) return;
			this.#flush();
			if (e instanceof ApiError && e.status === 401) this.#onUnauthorized?.();
			this.status = 'failed';
			this.error = logErrorMessage(e);
		} finally {
			if (this.#controller === controller) this.#controller = null;
		}
	}

	/** Stops the stream (the server then closes the Docker request). */
	stop(): void {
		if (!this.#controller) return;
		this.#controller.abort();
		this.#controller = null;
		this.#flush();
		if (this.active) this.status = 'idle';
	}

	clear(): void {
		this.#pending = [];
		this.lines = [];
		this.dropped = 0;
	}

	#onMessage(message: SseMessage): void {
		if (message.event === 'log') {
			const line = parseLogLine(message.data);
			if (!line) return;
			this.#pending.push({ id: this.#nextId++, ...line, truncated: isTruncated(line.line) });
			this.#timer ??= setTimeout(() => this.#flush(), this.#flushMs);
		} else if (message.event === 'end') {
			this.end = parseLogEnd(message.data);
		}
	}

	#flush(): void {
		if (this.#timer) clearTimeout(this.#timer);
		this.#timer = null;
		if (!this.#pending.length) return;
		const all = this.lines.concat(this.#pending);
		this.#pending = [];
		const extra = all.length - this.#max;
		if (extra > 0) {
			this.dropped += extra;
			this.lines = all.slice(extra);
		} else {
			this.lines = all;
		}
	}
}
