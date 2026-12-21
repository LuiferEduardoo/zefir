import { describe, expect, it } from 'vitest';
import { ApiError } from './client.ts';
import { createSseParser, streamSse, type SseMessage } from './sse-stream.ts';

function parse(chunks: string[], end = false): SseMessage[] {
	const out: SseMessage[] = [];
	const parser = createSseParser((m) => out.push(m));
	for (const chunk of chunks) parser.push(chunk);
	if (end) parser.end();
	return out;
}

describe('createSseParser', () => {
	it('parses named events across chunk boundaries', () => {
		expect(parse(['event: log\nda', 'ta: {"line":"a"}\n', '\n: keep-alive\n\nevent: end\ndata: {}\n\n'])).toEqual([
			{ event: 'log', data: '{"line":"a"}' },
			{ event: 'end', data: '{}' }
		]);
	});

	it('handles CRLF, multi-line data and default event names', () => {
		expect(parse(['data: a\r\ndata: b\r', '\n\r\n'])).toEqual([{ event: 'message', data: 'a\nb' }]);
	});

	it('flushes a trailing message on end', () => {
		expect(parse(['event: end\ndata: {"reason":"eof"}'], true)).toEqual([
			{ event: 'end', data: '{"reason":"eof"}' }
		]);
	});
});

describe('streamSse', () => {
	it('reads a stream to its end', async () => {
		const body = new ReadableStream({
			start(controller) {
				const enc = new TextEncoder();
				controller.enqueue(enc.encode('event: log\ndata: 1\n\n'));
				controller.enqueue(enc.encode('event: end\ndata: 2\n\n'));
				controller.close();
			}
		});
		const fetch = (async () => new Response(body, { status: 200 })) as unknown as typeof globalThis.fetch;
		const seen: string[] = [];
		let opened = false;
		await streamSse('/x', (m) => seen.push(m.event), { fetch, onOpen: () => (opened = true) });
		expect(opened).toBe(true);
		expect(seen).toEqual(['log', 'end']);
	});

	it('rejects with the HTTP status', async () => {
		const fetch = (async () =>
			new Response('{"error":"too many log streams"}', { status: 503 })) as unknown as typeof globalThis.fetch;
		const error = (await streamSse('/x', () => {}, { fetch }).catch((e: unknown) => e)) as ApiError;
		expect(error).toBeInstanceOf(ApiError);
		expect(error.status).toBe(503);
		expect(error.message).toBe('too many log streams');
	});
});
