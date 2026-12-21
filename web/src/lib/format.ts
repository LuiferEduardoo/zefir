// Formatting helpers. All timestamps are Unix milliseconds.

const UNITS = ['B', 'KiB', 'MiB', 'GiB', 'TiB', 'PiB'];

/** 1536 → "1.5 KiB". */
export function formatBytes(bytes: number | null | undefined, digits = 1): string {
	if (bytes === null || bytes === undefined || !Number.isFinite(bytes)) return '—';
	const sign = bytes < 0 ? '-' : '';
	let value = Math.abs(bytes);
	let unit = 0;
	while (value >= 1024 && unit < UNITS.length - 1) {
		value /= 1024;
		unit++;
	}
	const text = unit === 0 ? String(Math.round(value)) : value.toFixed(value >= 100 ? 0 : digits);
	return `${sign}${text} ${UNITS[unit]}`;
}

export function formatRate(bytesPerSec: number | null | undefined): string {
	const text = formatBytes(bytesPerSec);
	return text === '—' ? text : `${text}/s`;
}

/** 12.345 → "12.3%". */
export function formatPercent(value: number | null | undefined, digits = 1): string {
	if (value === null || value === undefined || !Number.isFinite(value)) return '—';
	return `${value.toFixed(digits)}%`;
}

export function formatNumber(value: number | null | undefined, digits = 2): string {
	if (value === null || value === undefined || !Number.isFinite(value)) return '—';
	return Number.isInteger(value) ? String(value) : value.toFixed(digits);
}

/** Duration in seconds → "1h 5m", "42s", "3d 4h". */
export function formatDuration(totalSeconds: number | null | undefined): string {
	if (totalSeconds === null || totalSeconds === undefined || !Number.isFinite(totalSeconds)) return '—';
	let s = Math.max(0, Math.round(totalSeconds));
	if (s < 60) return `${s}s`;
	const d = Math.floor(s / 86400);
	s -= d * 86400;
	const h = Math.floor(s / 3600);
	s -= h * 3600;
	const m = Math.floor(s / 60);
	s -= m * 60;
	const parts: string[] = [];
	if (d) parts.push(`${d}d`);
	if (h) parts.push(`${h}h`);
	if (m && parts.length < 2) parts.push(`${m}m`);
	if (s && parts.length < 2 && !d) parts.push(`${s}s`);
	return parts.slice(0, 2).join(' ');
}

export function formatDurationMs(ms: number | null | undefined): string {
	if (ms === null || ms === undefined) return '—';
	if (ms < 1000) return `${Math.max(0, Math.round(ms))}ms`;
	return formatDuration(ms / 1000);
}

/** "5 minutes ago", "in 2 hours", "just now". */
export function formatRelative(at: number | null | undefined, now: number = Date.now()): string {
	if (at === null || at === undefined || !Number.isFinite(at)) return '—';
	const diff = Math.round((at - now) / 1000);
	const abs = Math.abs(diff);
	if (abs < 5) return 'just now';
	const steps: [number, string][] = [
		[60, 'second'],
		[3600, 'minute'],
		[86400, 'hour'],
		[86400 * 30, 'day'],
		[86400 * 365, 'month'],
		[Infinity, 'year']
	];
	const sizes = [1, 60, 3600, 86400, 86400 * 30, 86400 * 365];
	let i = 0;
	while (abs >= steps[i][0]) i++;
	const n = Math.floor(abs / sizes[i]);
	const unit = `${steps[i][1]}${n === 1 ? '' : 's'}`;
	return diff < 0 ? `${n} ${unit} ago` : `in ${n} ${unit}`;
}

const pad = (n: number, w = 2) => String(n).padStart(w, '0');

/** Local "2026-01-01 12:00:05". */
export function formatTimestamp(at: number | null | undefined): string {
	if (at === null || at === undefined || !Number.isFinite(at)) return '—';
	const d = new Date(at);
	return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(
		d.getMinutes()
	)}:${pad(d.getSeconds())}`;
}

/** Local "12:00:05.123" (log lines). */
export function formatClock(at: number | null | undefined, millis = false): string {
	if (at === null || at === undefined || !Number.isFinite(at)) return '';
	const d = new Date(at);
	const base = `${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}`;
	return millis ? `${base}.${pad(d.getMilliseconds(), 3)}` : base;
}

/** ISO string for `<time datetime>`. */
export function isoTime(at: number | null | undefined): string | undefined {
	if (at === null || at === undefined || !Number.isFinite(at)) return undefined;
	return new Date(at).toISOString();
}

/** Shortens long ids for display ("3f2a9c1e…"). */
export function shortId(id: string | null | undefined, length = 8): string {
	if (!id) return '—';
	return id.length > length ? `${id.slice(0, length)}…` : id;
}

/** "deploy" → "Deploy", "starting_candidate" → "Starting candidate". */
export function humanize(value: string): string {
	const text = value.replace(/[_-]+/g, ' ').trim();
	return text.charAt(0).toUpperCase() + text.slice(1);
}
