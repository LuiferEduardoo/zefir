import { render } from 'svelte/server';
import { describe, expect, it } from 'vitest';
import type { Backup, BackupDestination, BackupPolicy } from '../../api/types.ts';
import { draftFromSuggestion } from '../../backups.ts';
import BackupDestinationForm from './BackupDestinationForm.svelte';
import BackupDestinationList from './BackupDestinationList.svelte';
import BackupPolicyForm from './BackupPolicyForm.svelte';
import BackupPolicyList from './BackupPolicyList.svelte';
import BackupTable from './BackupTable.svelte';
import RestoreDialog from './RestoreDialog.svelte';

const backup = (over: Partial<Backup> = {}): Backup => ({
	id: 'b1',
	kind: 'scheduled',
	policy_id: 'p1',
	project: 'shop',
	service: 'db',
	service_id: 's1',
	node: 'edge-1',
	engine: 'postgres',
	database: 'app',
	destination: 'local',
	destination_name: null,
	key: 'k',
	status: 'succeeded',
	phase: null,
	size: 2048,
	sha256: 'ab',
	error: null,
	source_id: null,
	requested_by: null,
	restorable: true,
	created_at: 0,
	started_at: 0,
	finished_at: 0,
	deleting: false,
	delete_error: null,
	...over
});

const destination: BackupDestination = {
	id: 'd1',
	name: 'offsite',
	endpoint: 'https://s3.example.com',
	region: 'auto',
	bucket: 'dumps',
	prefix: 'zefir',
	access_key_id: 'AK',
	addressing: 'path',
	created_at: 0,
	updated_at: 0
};

const nothing = () => {};
const actions = { onRestore: nothing, onDelete: nothing, onForget: nothing };
const table = (row: Backup, props = {}) => render(BackupTable, { props: { backups: [row], ...props } }).body;

describe('BackupTable', () => {
	it('shows the backup without actions to those who cannot act', () => {
		const body = table(backup());
		expect(body).toContain('Disk of edge-1');
		expect(body).toContain('2.0 KiB');
		expect(body).not.toContain('<button');
	});

	it('offers only what a row allows', () => {
		const buttons = (over: Partial<Backup>) =>
			[...table(backup(over), actions).matchAll(/<button[^>]*>(.*?)<\/button>/gs)].map((m) =>
				m[1].replace(/<!--.*?-->/g, '').trim()
			);
		expect(buttons({})).toEqual(['Restore', 'Delete']);
		expect(buttons({ status: 'running', restorable: false })).toEqual([]);
		expect(buttons({ status: 'failed', restorable: false, error: 'x' })).toEqual(['Delete']);
		expect(buttons({ deleting: true, delete_error: 'access denied' })).toEqual(['Forget']);
	});

	it('shows why a backup failed', () => {
		expect(table(backup({ status: 'failed', error: 'no space left on device' }))).toContain('no space left on device');
	});
});

describe('RestoreDialog', () => {
	const dialog = (row: Backup) =>
		render(RestoreDialog, { props: { backup: row, busy: false, error: null, onRestore: nothing, onClose: nothing } }).body;

	it('starts disabled, asking for the name of the service, with the safety backup on', () => {
		const body = dialog(backup());
		expect(body).toContain('Type shop/db to confirm');
		expect(body).toMatch(/<button[^>]*type="submit"[^>]*disabled/);
		expect(body).toMatch(/<input[^>]*type="checkbox"[^>]*checked/);
	});

	it('warns about a restore that can stop halfway, but not for PostgreSQL', () => {
		expect(dialog(backup())).not.toContain('left incomplete');
		expect(dialog(backup({ engine: 'mysql' }))).toContain('left incomplete');
	});
});

describe('policies', () => {
	const policy: BackupPolicy = {
		id: 'p1',
		service_id: 's1',
		engine: 'postgres',
		database: 'app',
		username: 'app',
		password_key: 'POSTGRES_PASSWORD',
		destination: 'd1',
		schedule: 'daily 03:00',
		keep: 7,
		next_run_at: 0,
		created_at: 0,
		updated_at: 0
	};

	it('are listed with the actions of each role', () => {
		const base = { policies: [policy], destinations: [destination] };
		const viewer = render(BackupPolicyList, { props: base }).body;
		expect(viewer).toContain('offsite');
		expect(viewer).toContain('Every day at 03:00 UTC');
		expect(viewer).not.toContain('<button');
		const operator = render(BackupPolicyList, { props: { ...base, onRun: nothing } }).body;
		expect(operator.match(/<button/g)).toHaveLength(1);
		expect(operator).toContain('Back up now');
	});

	it('warn in the form that the node’s disk is lost with it', () => {
		const draft = draftFromSuggestion({ engine: 'mysql', database: 'app', username: 'root', password_key: 'K' });
		const props = { destinations: [destination], secretKeys: ['K'], busy: false, error: null, onSubmit: nothing, onCancel: nothing };
		const local = render(BackupPolicyForm, { props: { ...props, draft } }).body;
		expect(local).toContain('is lost with the server');
		expect(local).toContain('Use root');
		const offsite = render(BackupPolicyForm, { props: { ...props, draft: { ...draft, destination: 'd1' } } }).body;
		expect(offsite).not.toContain('is lost with the server');
	});
});

describe('destinations', () => {
	it('never show a secret, even if one leaks into the data', () => {
		const leaked = { ...destination, secret_access_key: 'topsecret' };
		const list = render(BackupDestinationList, { props: { destinations: [leaked], onEdit: nothing, onRemove: nothing } }).body;
		expect(list).toContain('dumps/zefir');
		const form = render(BackupDestinationForm, {
			props: { saved: leaked, busy: false, error: null, onSubmit: async () => true }
		}).body;
		expect(form).toContain('Leave it empty to keep the saved one.');
		expect(list + form).not.toContain('topsecret');
	});
});
