// Server-Sent Events over `fetch`.
//
// `EventSource` hides the HTTP status of a failed connection; the log viewer
// needs it (409: never deployed, 503: too many log streams), so it reads the
// stream with `fetch` and parses it here.

import { ApiError, errorFromResponse } from './client.ts';

export interface SseMessage {
	event: string;
	data: string;
}

/**
 * Incremental parser of the `text/event-stream` format: feed it decoded text
 * chunks; it calls `onMessage` for each complete message. Comments (`:`) and
 * `id`/`retry` fields are ignored.
 */
export function createSseParser(onMessage: (message: SseMessage) => void) {
	let buffer = '';
	let event = '';
	let data: string[] = [];

	const dispatch = () => {
		if (data.length) onMessage({ event: event || 'message', data: data.join('\n') });
		event = '';
		data = [];
	};

	const line = (text: string) => {
		if (text === '') return dispatch();
		if (text.startsWith(':')) return;
		const colon = text.indexOf(':');
		const field = colon === -1 ? text : text.slice(0, colon);
		let value = colon === -1 ? '' : text.slice(colon + 1);
		if (value.startsWith(' ')) value = value.slice(1);
		if (field === 'event') event = value;
		else if (field === 'data') data.push(value);
	};

	return {
		push(chunk: string): void {
			buffer += chunk;
			let index: number;
			while ((index = buffer.search(/\r\n|\r|\n/)) !== -1) {
				const text = buffer.slice(0, index);
				const newline = buffer.startsWith('\r\n', index) ? 2 : 1;
				// A lone '\r' at the end may be the first half of '\r\n': wait for more.
				if (buffer[index] === '\r' && index === buffer.length - 1) break;
				buffer = buffer.slice(index + newline);
				line(text);
			}
		},
		/** Flushes a final message not followed by a blank line. */
		end(): void {
			if (buffer) line(buffer);
			buffer = '';
			dispatch();
		}
	};
}

export interface StreamOptions {
	signal?: AbortSignal;
	fetch?: typeof fetch;
	onOpen?: () => void;
}

/**
 * Reads an SSE endpoint until it ends. Rejects with `ApiError` for a non-2xx
 * answer, and with the abort error when `signal` aborts.
 */
export async function streamSse(
	url: string,
	onMessage: (message: SseMessage) => void,
	options: StreamOptions = {}
): Promise<void> {
	const doFetch = options.fetch ?? globalThis.fetch.bind(globalThis);
	let response: Response;
	try {
		response = await doFetch(url, {
			headers: { Accept: 'text/event-stream' },
			credentials: 'same-origin',
			cache: 'no-store',
			signal: options.signal
		});
	} catch (cause) {
		if (cause instanceof DOMException && cause.name === 'AbortError') throw cause;
		throw new ApiError(0, 'Network error: the server could not be reached.');
	}
	if (!response.ok) throw await errorFromResponse(response);
	options.onOpen?.();
	if (!response.body) return;

	const parser = createSseParser(onMessage);
	const reader = response.body.pipeThrough(new TextDecoderStream()).getReader();
	for (;;) {
		const { done, value } = await reader.read();
		if (done) break;
		parser.push(value);
	}
	parser.end();
}
