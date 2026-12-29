// The history shown by the Backups page and by a service's: loads it, keeps
// it current with live events, and restores and deletes.

import type { Api } from './api/endpoints.ts';
import type { Backup, LiveEvent, RestoreBody } from './api/types.ts';
import { isBackupActive, upsertBackup } from './backups.ts';
import { t } from './i18n/i18n.svelte.ts';
import { Action } from './stores/action.svelte.ts';

type BackupsApi = Pick<Api['backups'], 'list' | 'restore' | 'remove' | 'forget'>;

export class BackupHistory {
	backups = $state<Backup[]>([]);
	loading = $state(true);
	error = $state<unknown>(null);
	/** The backup whose restore dialog is open. */
	restoring = $state<Backup | null>(null);
	readonly restore = new Action();
	readonly remove = new Action();
	readonly active = $derived(this.backups.some(isBackupActive));

	#api: BackupsApi;
	#scope: () => { project?: string; service?: string };
	#notify: (message: string) => void;
	/** Ignores answers for a service that is no longer shown. */
	#load = 0;

	constructor(
		api: BackupsApi,
		notify: (message: string) => void,
		scope: () => { project?: string; service?: string } = () => ({})
	) {
		this.#api = api;
		this.#notify = notify;
		this.#scope = scope;
	}

	async load(): Promise<void> {
		const load = ++this.#load;
		try {
			const backups = await this.#api.list(this.#scope());
			if (load !== this.#load) return;
			this.backups = backups;
			this.error = null;
		} catch (e) {
			if (load === this.#load) this.error = e;
		} finally {
			if (load === this.#load) this.loading = false;
		}
	}

	onEvent(event: LiveEvent): void {
		if (event.type !== 'backup') return;
		const { project, service } = this.#scope();
		if ((project && event.data.project !== project) || (service && event.data.service !== service)) return;
		const known = this.backups.find((b) => b.id === event.data.id);
		// Events do not carry the destination's name.
		const destination_name =
			known?.destination_name ??
			this.backups.find((b) => b.destination === event.data.destination)?.destination_name ??
			null;
		if (event.data.destination !== 'local' && !destination_name) void this.load();
		else this.backups = upsertBackup(this.backups, { ...event.data, destination_name });
	}

	open(backup: Backup): void {
		this.restore.reset();
		this.restoring = backup;
	}

	async startRestore(body: RestoreBody): Promise<void> {
		const backup = this.restoring;
		if (!backup) return;
		const started = await this.restore.run(() => this.#api.restore(backup.id, body));
		if (!started) return;
		this.restoring = null;
		this.#notify(t('backups.restoreStarted'));
		await this.load();
	}

	async delete(backup: Backup): Promise<void> {
		const done = await this.remove.run(async () => ({ pending: await this.#api.remove(backup.id) }));
		if (!done) return;
		this.#notify(done.pending ? t('backups.deletePending') : t('backups.deleted'));
		await this.load();
	}

	async forget(backup: Backup): Promise<void> {
		const done = await this.remove.run(async () => {
			await this.#api.forget(backup.id);
			return true;
		});
		if (!done) return;
		this.#notify(t('backups.forgotten'));
		await this.load();
	}
}
