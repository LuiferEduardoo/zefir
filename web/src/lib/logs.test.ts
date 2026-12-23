import { afterEach, describe, expect, it, vi } from 'vitest';
import { ApiError } from './api/client.ts';
import type { SseMessage, StreamOptions } from './api/sse-stream.ts';
import { i18n } from './i18n/i18n.svelte.ts';
import { LogSession, isTruncated, logErrorMessage } from './logs.svelte.ts';

type Emit = (m: SseMessage) => void;

function fakeStream(script: (emit: Emit, options: StreamOptions) => Promise<void>) {
	return async (_url: string, onMessage: Emit, options: StreamOptions = {}) => {
		options.onOpen?.();
		await script(onMessage, options);
	};
}

const log = (line: string, stream = 'stdout') => ({ event: 'log', data: JSON.stringify({ stream, line, at: 1 }) });

describe('LogSession', () => {
	it('collects lines and the end reason', async () => {
		const session = new LogSession({
			stream: fakeStream(async (emit) => {
				emit(log('a'));
				emit(log('b', 'stderr'));
				emit({ event: 'end', data: '{"reason":"eof"}' });
			})
		});
		await session.start('/logs');
		expect(session.status).toBe('ended');
		expect(session.lines.map((l) => [l.line, l.stream])).toEqual([
			['a', 'stdout'],
			['b', 'stderr']
		]);
		expect(session.end).toEqual({ reason: 'eof' });
	});

	it('keeps the node of merged lines', async () => {
		const session = new LogSession({
			stream: fakeStream(async (emit) => {
				emit({ event: 'log', data: JSON.stringify({ node: 'edge-1', stream: 'stdout', line: 'a', at: 1 }) });
				emit(log('b'));
			})
		});
		await session.start('/logs');
		expect(session.lines.map((l) => [l.node, l.line])).toEqual([
			['edge-1', 'a'],
			[null, 'b']
		]);
	});

	it('keeps at most `max` lines', async () => {
		const session = new LogSession({
			max: 2,
			stream: fakeStream(async (emit) => {
				for (const l of ['1', '2', '3', '4']) emit(log(l));
			})
		});
		await session.start('/logs');
		expect(session.lines.map((l) => l.line)).toEqual(['3', '4']);
		expect(session.dropped).toBe(2);
	});

	it('explains failures and reports 401', async () => {
		const onUnauthorized = vi.fn();
		const failing = (status: number, message = 'x') =>
			new LogSession({
				onUnauthorized,
				stream: async () => {
					throw new ApiError(status, message);
				}
			});
		const limited = failing(503, 'too many log streams are open (at most 32), retry later');
		await limited.start('/logs');
		expect(limited.status).toBe('failed');
		expect(limited.error).toMatch(/at most 32/);

		await failing(401).start('/logs');
		expect(onUnauthorized).toHaveBeenCalledTimes(1);
	});

	it('stops quietly when aborted', async () => {
		const session = new LogSession({
			stream: fakeStream(
				(_emit, options) =>
					new Promise((_resolve, reject) =>
						options.signal?.addEventListener('abort', () => reject(new DOMException('aborted', 'AbortError')))
					)
			)
		});
		const done = session.start('/logs');
		expect(session.status).toBe('streaming');
		session.stop();
		await done;
		expect(session.status).toBe('idle');
		expect(session.error).toBeNull();
	});
});

describe('log helpers', () => {
	it('detects truncated lines', () => {
		expect(isTruncated('x'.repeat(16 * 1024) + '…')).toBe(true);
		expect(isTruncated('short…')).toBe(false);
	});

	it('explains common statuses', () => {
		expect(logErrorMessage(new ApiError(409, 'conflict'))).toMatch(/never been deployed/);
		expect(logErrorMessage(new ApiError(409, 'service `api` is not placed on node `x`'))).toBe(
			'service `api` is not placed on node `x`'
		);
		expect(logErrorMessage(new ApiError(500, 'boom'))).toBe('boom');
		expect(logErrorMessage(new ApiError(503, 'no agent is attached'))).toBe('no agent is attached');
	});
});

describe('log helpers in Spanish', () => {
	afterEach(() => {
		i18n.locale = 'en';
	});

	it('explains common statuses in Spanish', () => {
		i18n.locale = 'es';
		expect(logErrorMessage(new ApiError(409, 'conflict'))).toMatch(/nunca se ha desplegado/);
		expect(logErrorMessage(new ApiError(404, 'not found'))).toBe('Servicio desconocido.');
	});
});
