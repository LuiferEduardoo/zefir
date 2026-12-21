import { describe, expect, it } from 'vitest';
import {
	formatBytes,
	formatDuration,
	formatDurationMs,
	formatNumber,
	formatPercent,
	formatRate,
	formatRelative,
	humanize,
	isoTime,
	shortId
} from './format.ts';

describe('format', () => {
	it('formats bytes with binary units', () => {
		expect(formatBytes(512)).toBe('512 B');
		expect(formatBytes(1536)).toBe('1.5 KiB');
		expect(formatBytes(150 * 1024 * 1024)).toBe('150 MiB');
		expect(formatBytes(-2048)).toBe('-2.0 KiB');
		expect(formatBytes(null)).toBe('—');
		expect(formatRate(2048)).toBe('2.0 KiB/s');
		expect(formatRate(undefined)).toBe('—');
	});

	it('formats percentages and numbers', () => {
		expect(formatPercent(12.345)).toBe('12.3%');
		expect(formatPercent(Number.NaN)).toBe('—');
		expect(formatNumber(3)).toBe('3');
		expect(formatNumber(3.14159)).toBe('3.14');
	});

	it('formats durations with at most two units', () => {
		expect(formatDuration(42)).toBe('42s');
		expect(formatDuration(65)).toBe('1m 5s');
		expect(formatDuration(3900)).toBe('1h 5m');
		expect(formatDuration(3 * 86400 + 4 * 3600 + 5)).toBe('3d 4h');
		expect(formatDuration(-5)).toBe('0s');
		expect(formatDurationMs(250)).toBe('250ms');
		expect(formatDurationMs(90_000)).toBe('1m 30s');
	});

	it('formats relative times', () => {
		const now = 1_000_000_000;
		expect(formatRelative(now - 2000, now)).toBe('just now');
		expect(formatRelative(now - 60_000, now)).toBe('1 minute ago');
		expect(formatRelative(now - 5 * 3_600_000, now)).toBe('5 hours ago');
		expect(formatRelative(now + 2 * 86_400_000, now)).toBe('in 2 days');
		expect(formatRelative(null, now)).toBe('—');
	});

	it('formats ids and labels', () => {
		expect(shortId('0123456789abcdef')).toBe('01234567…');
		expect(shortId('abc')).toBe('abc');
		expect(shortId(null)).toBe('—');
		expect(humanize('starting_candidate')).toBe('Starting candidate');
		expect(isoTime(0)).toBe('1970-01-01T00:00:00.000Z');
		expect(isoTime(null)).toBeUndefined();
	});
});
