import { describe, expect, it } from 'vitest';
import { ApiError } from './api/client.ts';
import type { SseMessage, StreamOptions } from './api/sse-stream.ts';
import type { BuildLogEnd } from './api/types.ts';
import { BuildLog } from './build-log.svelte.ts';

type Emit = (m: SseMessage) => void;

function fakeStream(script: (emit: Emit) => Promise<void>) {
	return async (_url: string, onMessage: Emit, options: StreamOptions = {}) => {
		options.onOpen?.();
		await script(onMessage);
	};
}

const line = (text: string) => ({ event: 'log', data: JSON.stringify({ line: text }) });

describe('BuildLog', () => {
	it('collects the lines and the end event', async () => {
		const ends: BuildLogEnd[] = [];
		const log = new BuildLog({
			onEnd: (end) => ends.push(end),
			stream: fakeStream(async (emit) => {
				emit(line('#1 [internal] load build definition'));
				emit({ event: 'log', data: 'garbage' });
				emit(line('#2 DONE 0.1s'));
				emit({ event: 'end', data: '{"status":"succeeded","error":null,"rollout_id":"r1"}' });
			})
		});
		await log.start('/builds/b1/logs');
		expect(log.status).toBe('ended');
		expect(log.lines).toEqual(['#1 [internal] load build definition', '#2 DONE 0.1s']);
		expect(log.end).toEqual({ status: 'succeeded', error: null, rollout_id: 'r1' });
		expect(ends).toHaveLength(1);
	});

	it('keeps at most `max` lines', async () => {
		const log = new BuildLog({
			max: 2,
			stream: fakeStream(async (emit) => ['a', 'b', 'c'].forEach((l) => emit(line(l))))
		});
		await log.start('/logs');
		expect(log.lines).toEqual(['b', 'c']);
	});

	it('reports a failed request and an expired session', async () => {
		let expired = false;
		const log = new BuildLog({
			onUnauthorized: () => (expired = true),
			stream: async () => {
				throw new ApiError(401, 'not authenticated');
			}
		});
		await log.start('/logs');
		expect(log.status).toBe('failed');
		expect(log.error).toBe('not authenticated');
		expect(expired).toBe(true);
	});
});
