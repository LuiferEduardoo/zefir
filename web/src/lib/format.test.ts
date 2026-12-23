import { afterEach, describe, expect, it } from 'vitest';
import { i18n } from './i18n/i18n.svelte.ts';
import {
	formatBytes,
	formatCommand,
	formatDuration,
	formatDurationMs,
	formatNumber,
	formatPercent,
	formatRate,
	formatRelative,
	formatTimestamp,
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

describe('format in Spanish', () => {
	afterEach(() => {
		i18n.locale = 'en';
	});

	it('uses the locale for decimals, relative times and dates', () => {
		i18n.locale = 'es';
		const now = 1_000_000_000;
		expect(formatBytes(1536)).toBe('1,5 KiB');
		expect(formatPercent(12.345)).toBe('12,3%');
		expect(formatNumber(3.14159)).toBe('3,14');
		expect(formatRelative(now - 2000, now)).toBe('justo ahora');
		expect(formatRelative(now - 5 * 3_600_000, now)).toBe('hace 5 horas');
		expect(formatRelative(now + 2 * 86_400_000, now)).toBe('dentro de 2 días');
		const at = new Date(2026, 0, 15, 9, 5, 7).getTime();
		expect(formatTimestamp(at)).toContain('2026');
		expect(formatTimestamp(at)).toMatch(/ene/);
		i18n.locale = 'en';
		expect(formatTimestamp(at)).toMatch(/Jan/);
	});
});

describe('formatCommand', () => {
	it('quotes arguments with spaces, quotes or nothing in them', () => {
		expect(formatCommand(['redis-server', '--appendonly', 'yes'])).toBe('redis-server --appendonly yes');
		expect(formatCommand(['sh', '-c', 'exec redis-server --requirepass "$REDIS_PASSWORD"'])).toBe(
			`sh -c 'exec redis-server --requirepass "$REDIS_PASSWORD"'`
		);
		expect(formatCommand(["it's", ''])).toBe(`'it'\\''s' ''`);
	});
});
