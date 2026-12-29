import { describe, expect, it, vi } from 'vitest';
import type { Backup } from './api/types.ts';
import { BackupHistory } from './backup-history.svelte.ts';

const backup = (id: string, over: Partial<Backup> = {}): Backup =>
	({
		id,
		project: 'shop',
		service: 'db',
		destination: 'local',
		destination_name: null,
		status: 'succeeded',
		created_at: 1,
		...over
	}) as Backup;

function setup(rows: Backup[], scope?: () => { project?: string; service?: string }) {
	const api = {
		list: vi.fn(async () => rows),
		restore: vi.fn(async () => backup('r')),
		remove: vi.fn(async (): Promise<Backup | undefined> => undefined),
		forget: vi.fn(async () => {})
	};
	const messages: string[] = [];
	return { api, messages, history: new BackupHistory(api, (m) => messages.push(m), scope) };
}

describe('BackupHistory', () => {
	it('follows live events, keeping the name of the destination', async () => {
		const { api, history } = setup([backup('a', { destination: 'd1', destination_name: 'offsite' })]);
		await history.load();
		history.onEvent({ type: 'backup', data: backup('b', { destination: 'd1', status: 'running', created_at: 2 }) });
		expect(history.backups.map((b) => [b.id, b.destination_name])).toEqual([
			['b', 'offsite'],
			['a', 'offsite']
		]);
		expect(history.active).toBe(true);
		// An unknown destination is asked for.
		history.onEvent({ type: 'backup', data: backup('c', { destination: 'd2' }) });
		expect(api.list).toHaveBeenCalledTimes(2);
	});

	it('ignores the events of other services', async () => {
		const { history } = setup([], () => ({ project: 'shop', service: 'db' }));
		await history.load();
		history.onEvent({ type: 'backup', data: backup('x', { service: 'other' }) });
		expect(history.backups).toEqual([]);
		history.onEvent({ type: 'backup', data: backup('y') });
		expect(history.backups).toHaveLength(1);
	});

	it('keeps the restore dialog open when the server refuses', async () => {
		const { api, history, messages } = setup([backup('a')]);
		const body = { target: 'shop/db', confirm: 'shop/db', safety_backup: true };
		history.open(backup('a'));
		api.restore.mockRejectedValueOnce(new Error('edge-1 is offline'));
		await history.startRestore(body);
		expect(history.restoring?.id).toBe('a');
		expect(history.restore.error).toContain('edge-1 is offline');
		await history.startRestore(body);
		expect(api.restore).toHaveBeenLastCalledWith('a', body);
		expect(history.restoring).toBeNull();
		expect(messages).toEqual(['Restore started.']);
	});

	it('says when a file is still to be deleted', async () => {
		const { api, history, messages } = setup([backup('a')]);
		api.remove.mockResolvedValueOnce(backup('a', { deleting: true }));
		await history.delete(backup('a'));
		await history.delete(backup('a'));
		await history.forget(backup('a'));
		expect(messages).toEqual([
			'The file could not be deleted yet. Zefir keeps trying.',
			'Backup deleted.',
			'Record removed.'
		]);
	});
});
