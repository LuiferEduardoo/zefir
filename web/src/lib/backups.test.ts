import { afterEach, describe, expect, it } from 'vitest';
import type { Backup, BackupDestination, BackupPolicy } from './api/types.ts';
import {
	backupPlace,
	backupState,
	destinationBody,
	destinationDraft,
	draftFromPolicy,
	draftFromSuggestion,
	formatSchedule,
	localRun,
	needsSecret,
	nextRun,
	parseSchedule,
	policyBody,
	scheduleText,
	upsertBackup
} from './backups.ts';
import { i18n } from './i18n/i18n.svelte.ts';

afterEach(() => {
	i18n.locale = 'en';
});

describe('schedules', () => {
	it('read and write what the API uses', () => {
		for (const schedule of ['manual', 'daily 03:00', 'weekly friday 23:30'])
			expect(formatSchedule(parseSchedule(schedule))).toBe(schedule);
	});

	it('are described in the current language', () => {
		expect(scheduleText('weekly sunday 03:00')).toBe('Every Sunday at 03:00 UTC');
		i18n.locale = 'es';
		expect(scheduleText('weekly sunday 03:00')).toBe('Cada domingo a las 03:00 UTC');
		expect(scheduleText('manual')).toBe('Solo a mano');
	});

	// 2026-01-01 was a Thursday.
	const now = Date.UTC(2026, 0, 1, 12);

	it('run next strictly after now, on the UTC day', () => {
		expect(nextRun(parseSchedule('daily 13:00'), now)).toBe(Date.UTC(2026, 0, 1, 13));
		expect(nextRun(parseSchedule('daily 12:00'), now)).toBe(Date.UTC(2026, 0, 2, 12));
		expect(nextRun(parseSchedule('weekly thursday 12:00'), now)).toBe(Date.UTC(2026, 0, 8, 12));
		expect(nextRun(parseSchedule('weekly wednesday 00:00'), now)).toBe(Date.UTC(2026, 0, 7));
		expect(nextRun(parseSchedule('manual'), now)).toBeNull();
		expect(nextRun({ every: 'daily', day: 'sunday', time: '25:00' }, now)).toBeNull();
	});

	it('are shown on the clock of the viewer, where the day may be another', () => {
		expect(localRun(parseSchedule('daily 03:00'), now, 'America/Bogota')).toBe('22:00');
		expect(localRun(parseSchedule('weekly sunday 03:00'), now, 'America/Bogota')).toMatch(/^Sat.*22:00$/);
	});
});

describe('policyBody', () => {
	const suggestion = { engine: 'postgres', database: 'app', username: 'app', password_key: 'POSTGRES_PASSWORD' } as const;

	it('turns the suggestion into a daily policy on the node’s disk', () => {
		expect(policyBody(draftFromSuggestion(suggestion))).toEqual({
			body: { ...suggestion, destination: 'local', schedule: 'daily 03:00', keep: 7 },
			errors: {}
		});
	});

	it('reports what is missing or wrong', () => {
		const draft = draftFromSuggestion({ engine: null, database: null, username: null, password_key: null });
		draft.schedule.time = '3am';
		draft.keep = '0';
		const { body, errors } = policyBody(draft);
		expect(body).toBeNull();
		expect(Object.keys(errors).sort()).toEqual(['database', 'engine', 'keep', 'passwordKey', 'time', 'username']);
	});

	it('saves every database of MongoDB only', () => {
		const draft = draftFromSuggestion({ ...suggestion, engine: 'mongodb', database: null });
		expect(policyBody(draft).body?.database).toBeNull();
		// The choice does not follow a change of engine.
		draft.engine = 'postgres';
		expect(policyBody(draft).errors.database).toBeDefined();
	});

	it('keeps an edited policy as it was', () => {
		const policy: BackupPolicy = {
			...suggestion,
			id: 'p',
			service_id: 's',
			destination: 'd1',
			schedule: 'weekly monday 04:15',
			keep: 14,
			next_run_at: 0,
			created_at: 0,
			updated_at: 0
		};
		const { id: _, service_id: _s, next_run_at: _n, created_at: _c, updated_at: _u, ...body } = policy;
		expect(policyBody(draftFromPolicy(policy)).body).toEqual(body);
	});
});

describe('destinationBody', () => {
	const saved: BackupDestination = {
		id: 'd1',
		name: 'offsite',
		endpoint: 'https://s3.example.com',
		region: 'auto',
		bucket: 'dumps',
		prefix: null,
		access_key_id: 'AK',
		addressing: 'path',
		created_at: 0,
		updated_at: 0
	};

	it('needs every field and https', () => {
		const draft = { ...destinationDraft(), endpoint: 'http://s3.example.com' };
		const { body, errors } = destinationBody(draft);
		expect(body).toBeNull();
		expect(Object.keys(errors).sort()).toEqual(['accessKeyId', 'bucket', 'endpoint', 'name', 'secretAccessKey']);
	});

	it('keeps the saved secret unless it would go somewhere else', () => {
		const draft = { ...destinationDraft(saved), region: '', prefix: ' zefir ' };
		const { body } = destinationBody(draft, saved);
		expect(body).toMatchObject({ region: 'auto', prefix: 'zefir' });
		expect(body).not.toHaveProperty('secret_access_key');
		for (const change of [{ endpoint: 'https://other.example.com' }, { bucket: 'b' }, { accessKeyId: 'X' }]) {
			expect(needsSecret({ ...draft, ...change }, saved)).toBe(true);
			expect(destinationBody({ ...draft, ...change }, saved).errors.secretAccessKey).toBeDefined();
			expect(destinationBody({ ...draft, ...change, secretAccessKey: 's' }, saved).body?.secret_access_key).toBe('s');
		}
	});
});

describe('history rows', () => {
	it('say where the file is, also when its place is gone', () => {
		expect(backupPlace({ destination: 'local', destination_name: null, node: 'edge-1' })).toBe('Disk of edge-1');
		expect(backupPlace({ destination: 'local', destination_name: null, node: null })).toBe('Disk of a removed node');
		expect(backupPlace({ destination: 'd1', destination_name: 'offsite', node: 'edge-1' })).toBe('offsite');
		expect(backupPlace({ destination: 'd1', destination_name: null, node: 'edge-1' })).toBe('Deleted destination');
	});

	it('say what a running job does, and when a file is being deleted', () => {
		expect(backupState({ status: 'running', phase: 'safety_backup', deleting: false })).toBe('Saving the current data');
		expect(backupState({ status: 'running', phase: null, deleting: false })).toBe('Running');
		expect(backupState({ status: 'succeeded', phase: null, deleting: true })).toBe('Deleting');
	});

	it('are replaced or added in order', () => {
		const row = (id: string, created_at: number, size = 0) => ({ id, created_at, size }) as Backup;
		const list = [row('b', 2), row('a', 1)];
		expect(upsertBackup(list, row('c', 3)).map((b) => b.id)).toEqual(['c', 'b', 'a']);
		expect(upsertBackup(list, row('a', 1, 9))).toEqual([row('b', 2), row('a', 1, 9)]);
	});
});
