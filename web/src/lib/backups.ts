// Database backups (docs/backups.md): what the tables show, the policy and
// destination forms, and the rules around restoring.

import type {
	Backup,
	BackupDestination,
	BackupDestinationBody,
	BackupEngine,
	BackupPolicy,
	BackupPolicyBody,
	BackupSuggestion
} from './api/types.ts';
import type { Tone } from './components/atoms/tone.ts';
import { i18n, t, tv } from './i18n/i18n.svelte.ts';

export const BACKUP_ENGINES: readonly BackupEngine[] = ['postgres', 'mysql', 'mariadb', 'mongodb'];

/** The node's own disk, as a destination. */
export const LOCAL = 'local';

export const KEEP_MAX = 365;

/** Days in the API's spelling, as `Date.getUTCDay` counts them. */
export const WEEKDAYS = ['sunday', 'monday', 'tuesday', 'wednesday', 'thursday', 'friday', 'saturday'] as const;
export type Weekday = (typeof WEEKDAYS)[number];

// --- Tables ----------------------------------------------------------------------

export const isBackupActive = (backup: Pick<Backup, 'status'>): boolean =>
	backup.status === 'queued' || backup.status === 'running';

export function backupTone(backup: Pick<Backup, 'status'>): Tone {
	if (backup.status === 'succeeded') return 'success';
	return backup.status === 'failed' ? 'danger' : 'info';
}

/** "Succeeded", or what a running job is doing. */
export function backupState(backup: Pick<Backup, 'status' | 'phase' | 'deleting'>): string {
	if (backup.deleting) return t('backups.deleting');
	if (backup.status === 'running' && backup.phase) return tv('backups.phase', backup.phase);
	return tv('backups.status', backup.status);
}

/** Where the file is: a destination's name or a node's disk. */
export function backupPlace(backup: Pick<Backup, 'destination' | 'destination_name' | 'node'>): string {
	if (backup.destination !== LOCAL) return backup.destination_name ?? t('backups.destinationGone');
	return backup.node ? t('backups.diskOf', { node: backup.node }) : t('backups.diskOfGone');
}

export const databaseName = (database: string | null): string => database ?? t('backups.everyDatabase');

/** `project/service`, how a restore names its target. */
export const backupTarget = (backup: Pick<Backup, 'project' | 'service'>): string =>
	`${backup.project}/${backup.service}`;

/** `backups` with `next` replaced or added, newest first. */
export function upsertBackup(backups: readonly Backup[], next: Backup): Backup[] {
	return [...backups.filter((b) => b.id !== next.id), next].sort((a, b) => b.created_at - a.created_at);
}

// --- Schedules -------------------------------------------------------------------

export interface ScheduleDraft {
	every: 'manual' | 'daily' | 'weekly';
	day: Weekday;
	/** `HH:MM`, UTC. */
	time: string;
}

const TIME = /^([01]\d|2[0-3]):[0-5]\d$/;

export function parseSchedule(schedule: string): ScheduleDraft {
	const [every, ...rest] = schedule.split(' ');
	const time = rest.at(-1) ?? '03:00';
	const day = WEEKDAYS.find((d) => d === rest[0]) ?? 'sunday';
	return every === 'daily' || every === 'weekly' ? { every, day, time } : { every: 'manual', day, time };
}

export function formatSchedule({ every, day, time }: ScheduleDraft): string {
	if (every === 'manual') return every;
	return every === 'daily' ? `daily ${time}` : `weekly ${day} ${time}`;
}

/** The next time the schedule runs after `now`; `null` for a manual or wrong one. */
export function nextRun({ every, day, time }: ScheduleDraft, now: number = Date.now()): number | null {
	if (every === 'manual' || !TIME.test(time)) return null;
	const [hours, minutes] = time.split(':').map(Number);
	const next = new Date(now);
	next.setUTCHours(hours, minutes, 0, 0);
	const step = every === 'daily' ? 1 : 7;
	if (every === 'weekly') next.setUTCDate(next.getUTCDate() + ((WEEKDAYS.indexOf(day) - next.getUTCDay() + 7) % 7));
	if (next.getTime() <= now) next.setUTCDate(next.getUTCDate() + step);
	return next.getTime();
}

const local = (at: number, options: Intl.DateTimeFormatOptions, timeZone?: string) =>
	new Intl.DateTimeFormat(i18n.locale, { ...options, timeZone }).format(new Date(at));

/** The name of a UTC day in the current language. */
export function weekdayName(day: Weekday): string {
	// 2023-01-01 was a Sunday.
	return local(Date.UTC(2023, 0, 1 + WEEKDAYS.indexOf(day)), { weekday: 'long' }, 'UTC');
}

/** "Every day at 03:00 UTC". */
export function scheduleText(schedule: string): string {
	const draft = parseSchedule(schedule);
	if (draft.every === 'manual') return t('backups.scheduleManual');
	if (draft.every === 'daily') return t('backups.scheduleDaily', { time: draft.time });
	return t('backups.scheduleWeekly', { day: weekdayName(draft.day), time: draft.time });
}

/** The same moment on the viewer's clock ("Sun, 22:00"); `null` when there is none. */
export function localRun(draft: ScheduleDraft, now?: number, timeZone?: string): string | null {
	const at = nextRun(draft, now);
	if (at === null) return null;
	const time: Intl.DateTimeFormatOptions = { hour: '2-digit', minute: '2-digit', hourCycle: 'h23' };
	return local(at, draft.every === 'weekly' ? { weekday: 'short', ...time } : time, timeZone);
}

// --- Policy form -----------------------------------------------------------------

export interface PolicyDraft {
	engine: BackupEngine | '';
	database: string;
	/** MongoDB only. */
	allDatabases: boolean;
	username: string;
	passwordKey: string;
	destination: string;
	schedule: ScheduleDraft;
	keep: string;
}

export function draftFromSuggestion(suggestion: BackupSuggestion): PolicyDraft {
	return {
		engine: suggestion.engine ?? '',
		database: suggestion.database ?? '',
		allDatabases: suggestion.engine === 'mongodb' && !suggestion.database,
		username: suggestion.username ?? '',
		passwordKey: suggestion.password_key ?? '',
		destination: LOCAL,
		schedule: { every: 'daily', day: 'sunday', time: '03:00' },
		keep: '7'
	};
}

export function draftFromPolicy(policy: BackupPolicy): PolicyDraft {
	return {
		engine: policy.engine,
		database: policy.database ?? '',
		allDatabases: policy.database === null,
		username: policy.username,
		passwordKey: policy.password_key,
		destination: policy.destination,
		schedule: parseSchedule(policy.schedule),
		keep: String(policy.keep)
	};
}

/** Validates the form and builds the request. */
export function policyBody(draft: PolicyDraft): { body: BackupPolicyBody | null; errors: Record<string, string> } {
	const errors: Record<string, string> = {};
	const all = draft.engine === 'mongodb' && draft.allDatabases;
	const database = draft.database.trim();
	const username = draft.username.trim();
	const password_key = draft.passwordKey.trim();
	const keep = Number(draft.keep);
	if (!draft.engine) errors.engine = t('common.required');
	if (!all && !database) errors.database = t('common.required');
	if (!username) errors.username = t('common.required');
	if (!password_key) errors.passwordKey = t('common.required');
	if (draft.schedule.every !== 'manual' && !TIME.test(draft.schedule.time)) errors.time = t('backups.timeInvalid');
	if (!Number.isInteger(keep) || keep < 1 || keep > KEEP_MAX) errors.keep = t('backups.keepInvalid', { max: KEEP_MAX });
	if (!draft.engine || Object.keys(errors).length) return { body: null, errors };
	return {
		body: {
			engine: draft.engine,
			database: all ? null : database,
			username,
			password_key,
			destination: draft.destination,
			schedule: formatSchedule(draft.schedule),
			keep
		},
		errors
	};
}

// --- Destination form ------------------------------------------------------------

export interface DestinationDraft {
	name: string;
	endpoint: string;
	region: string;
	bucket: string;
	prefix: string;
	accessKeyId: string;
	secretAccessKey: string;
	virtualHost: boolean;
}

export function destinationDraft(saved?: BackupDestination): DestinationDraft {
	return {
		name: saved?.name ?? '',
		endpoint: saved?.endpoint ?? '',
		region: saved?.region ?? '',
		bucket: saved?.bucket ?? '',
		prefix: saved?.prefix ?? '',
		accessKeyId: saved?.access_key_id ?? '',
		// Write-only: the server never sends it back.
		secretAccessKey: '',
		virtualHost: saved?.addressing === 'virtual_host'
	};
}

/** Whether saving needs the secret again: it only ever goes to the place it was entered for. */
export function needsSecret(draft: DestinationDraft, saved?: BackupDestination): boolean {
	return (
		!saved ||
		draft.endpoint.trim() !== saved.endpoint ||
		draft.bucket.trim() !== saved.bucket ||
		draft.accessKeyId.trim() !== saved.access_key_id
	);
}

export function destinationBody(
	draft: DestinationDraft,
	saved?: BackupDestination
): { body: BackupDestinationBody | null; errors: Record<string, string> } {
	const errors: Record<string, string> = {};
	const endpoint = draft.endpoint.trim();
	for (const key of ['name', 'bucket', 'accessKeyId'] as const) if (!draft[key].trim()) errors[key] = t('common.required');
	if (!endpoint.startsWith('https://') || !URL.canParse(endpoint)) errors.endpoint = t('backups.endpointInvalid');
	if (!draft.secretAccessKey && needsSecret(draft, saved))
		errors.secretAccessKey = saved ? t('backups.secretAgain') : t('common.required');
	if (Object.keys(errors).length) return { body: null, errors };
	return {
		body: {
			name: draft.name.trim(),
			endpoint,
			region: draft.region.trim() || 'auto',
			bucket: draft.bucket.trim(),
			prefix: draft.prefix.trim() || null,
			access_key_id: draft.accessKeyId.trim(),
			addressing: draft.virtualHost ? 'virtual_host' : 'path',
			...(draft.secretAccessKey ? { secret_access_key: draft.secretAccessKey } : {})
		},
		errors
	};
}
