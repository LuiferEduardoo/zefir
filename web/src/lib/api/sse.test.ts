import { describe, expect, it } from 'vitest';
import { isLiveEventType, parseLiveEvent, parseLogEnd, parseLogLine } from './sse.ts';

describe('parseLogLine', () => {
	it('parses a log event', () => {
		expect(parseLogLine('{"node":"edge-1","stream":"stderr","line":"boom","at":1767225600123}')).toEqual({
			node: 'edge-1',
			stream: 'stderr',
			line: 'boom',
			at: 1767225600123
		});
	});

	it('defaults the stream and keeps a null timestamp and node', () => {
		expect(parseLogLine('{"stream":"weird","line":"x","at":null}')).toEqual({
			node: null,
			stream: 'stdout',
			line: 'x',
			at: null
		});
	});

	it('rejects malformed payloads', () => {
		expect(parseLogLine('not json')).toBeNull();
		expect(parseLogLine('[]')).toBeNull();
		expect(parseLogLine('{"stream":"stdout"}')).toBeNull();
	});
});

describe('parseLogEnd', () => {
	it('parses eof and error ends', () => {
		expect(parseLogEnd('{"reason":"eof"}')).toEqual({ reason: 'eof' });
		expect(parseLogEnd('{"reason":"error","error":"container gone"}')).toEqual({
			reason: 'error',
			error: 'container gone'
		});
	});

	it('treats unknown payloads as errors', () => {
		expect(parseLogEnd('garbage')).toEqual({ reason: 'error' });
	});
});

describe('parseLiveEvent', () => {
	it('knows every documented event', () => {
		for (const type of [
			'metrics',
			'health_changed',
			'crash_loop',
			'crash_loop_recovered',
			'disk_usage',
			'auto_restarted',
			'backup',
			'shedding',
			'alert',
			'node_liveness',
			'lagged'
		]) {
			expect(isLiveEventType(type)).toBe(true);
		}
		expect(isLiveEventType('message')).toBe(false);
	});

	it('parses a health change', () => {
		const event = parseLiveEvent(
			'health_changed',
			'{"node":"local","at":1,"service":{"id":"s","project":"shop","name":"api"},"from":"healthy","to":"unhealthy","reason":"HTTP 500"}'
		);
		expect(event?.type).toBe('health_changed');
		if (event?.type === 'health_changed') expect(event.data.service.name).toBe('api');
	});

	it('normalizes metrics without services', () => {
		const event = parseLiveEvent('metrics', '{"node":"local","at":5,"host":null}');
		expect(event?.type === 'metrics' && event.data.services).toEqual([]);
	});

	it('rejects unknown types and malformed data', () => {
		expect(parseLiveEvent('unknown', '{}')).toBeNull();
		expect(parseLiveEvent('alert', 'nope')).toBeNull();
		expect(parseLiveEvent('metrics', '{"node":"local"}')).toBeNull();
		expect(parseLiveEvent('lagged', '{}')).toBeNull();
		expect(parseLiveEvent('lagged', '{"skipped":3}')).toEqual({ type: 'lagged', data: { skipped: 3 } });
	});
});
