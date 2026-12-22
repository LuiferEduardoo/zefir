// Parsing helpers for Server-Sent Events payloads (`MessageEvent.data`).

import { LIVE_EVENT_TYPES, type LiveEvent, type LiveEventType, type LogEnd, type LogLine } from './types.ts';

function parseObject(data: string): Record<string, unknown> | null {
	try {
		const value: unknown = JSON.parse(data);
		return value && typeof value === 'object' && !Array.isArray(value)
			? (value as Record<string, unknown>)
			: null;
	} catch {
		return null;
	}
}

/** Parses a `log` event; returns null for malformed payloads. */
export function parseLogLine(data: string): LogLine | null {
	const obj = parseObject(data);
	if (!obj || typeof obj.line !== 'string') return null;
	const stream = obj.stream === 'stderr' ? 'stderr' : 'stdout';
	const at = typeof obj.at === 'number' && Number.isFinite(obj.at) ? obj.at : null;
	const node = typeof obj.node === 'string' && obj.node ? obj.node : null;
	return { node, stream, line: obj.line, at };
}

/** Parses an `end` event; unknown payloads count as an error end. */
export function parseLogEnd(data: string): LogEnd {
	const obj = parseObject(data);
	if (obj && obj.reason === 'eof') return { reason: 'eof' };
	const error = obj && typeof obj.error === 'string' ? obj.error : undefined;
	return error ? { reason: 'error', error } : { reason: 'error' };
}

export function isLiveEventType(type: string): type is LiveEventType {
	return (LIVE_EVENT_TYPES as readonly string[]).includes(type);
}

/** Parses one message of `GET /events`; returns null for unknown or malformed ones. */
export function parseLiveEvent(type: string, data: string): LiveEvent | null {
	if (!isLiveEventType(type)) return null;
	const obj = parseObject(data);
	if (!obj) return null;
	if (type === 'metrics') {
		if (typeof obj.at !== 'number') return null;
		if (!Array.isArray(obj.services)) obj.services = [];
	}
	if (type === 'lagged' && typeof obj.skipped !== 'number') return null;
	return { type, data: obj } as unknown as LiveEvent;
}
