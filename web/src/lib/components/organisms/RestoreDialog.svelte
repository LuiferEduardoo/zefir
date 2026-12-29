<script lang="ts">
	import type { Backup, RestoreBody } from '../../api/types.ts';
	import { backupPlace, backupTarget, databaseName } from '../../backups.ts';
	import { t } from '../../i18n/i18n.svelte.ts';
	import Button from '../atoms/Button.svelte';
	import Time from '../atoms/Time.svelte';
	import Notice from '../molecules/Notice.svelte';
	import TextField from '../molecules/TextField.svelte';

	interface Props {
		/** The backup to restore; mount the dialog with `{#key}` or `{#if}` per backup. */
		backup: Backup;
		busy: boolean;
		error: string | null;
		onRestore: (body: RestoreBody) => void;
		onClose: () => void;
	}

	let { backup, busy, error, onRestore, onClose }: Props = $props();

	let dialog = $state<HTMLDialogElement | null>(null);
	// svelte-ignore state_referenced_locally
	let target = $state(backupTarget(backup));
	let confirm = $state('');
	let safetyBackup = $state(true);

	const wanted = $derived(target.trim());
	const confirmed = $derived(wanted !== '' && confirm.trim() === wanted);
	// PostgreSQL is restored next to the live database and swapped at the end.
	const halfway = $derived(backup.engine !== 'postgres');

	$effect(() => {
		if (dialog && !dialog.open) dialog.showModal();
	});

	function submit(event: SubmitEvent) {
		event.preventDefault();
		if (confirmed) onRestore({ target: wanted, confirm: confirm.trim(), safety_backup: safetyBackup });
	}
</script>

<dialog bind:this={dialog} aria-labelledby="restore-title" onclose={onClose}>
	<form class="stack" onsubmit={submit} novalidate autocomplete="off">
		<h2 id="restore-title">{t('backups.restoreTitle')}</h2>
		<p>
			{t('backups.restoreWhat', { database: databaseName(backup.database), service: backupTarget(backup) })}
			<Time at={backup.created_at} absolute />
			<span class="muted">({backupPlace(backup)})</span>
		</p>
		<TextField
			label={t('backups.restoreTarget')}
			class="mono"
			spellcheck="false"
			autocapitalize="off"
			hint={t('backups.restoreTargetHint')}
			bind:value={target}
		/>
		<Notice tone="warning" title={t('backups.restoreWarning')}>
			{t('backups.restoreStop')}
			{#if halfway}{t('backups.restoreHalfway')}{/if}
		</Notice>
		<label class="choice">
			<input type="checkbox" bind:checked={safetyBackup} />
			<span>
				{t('backups.safetyBackup')}
				<span class={['small', safetyBackup ? 'muted' : 'danger']}
					>{safetyBackup ? t('backups.safetyBackupHint') : t('backups.noSafetyBackup')}</span
				>
			</span>
		</label>
		<TextField
			label={t('backups.confirmLabel', { target: wanted })}
			class="mono"
			spellcheck="false"
			autocapitalize="off"
			bind:value={confirm}
		/>
		{#if error}<Notice tone="danger">{error}</Notice>{/if}
		<div class="row">
			<Button type="submit" variant="danger" {busy} disabled={!confirmed}>{t('backups.restore')}</Button>
			<Button variant="ghost" onclick={onClose}>{t('common.cancel')}</Button>
		</div>
	</form>
</dialog>

<style>
	dialog {
		width: min(36rem, calc(100vw - 2rem));
		border: 1px solid var(--border);
		border-radius: var(--radius);
		background: var(--surface);
		color: var(--text);
		padding: 1.25rem;
	}
	dialog::backdrop {
		background: rgb(0 0 0 / 45%);
	}
	h2,
	p {
		margin: 0;
	}
	.choice {
		display: flex;
		gap: 0.5rem;
		align-items: flex-start;
	}
	.choice > span {
		display: flex;
		flex-direction: column;
	}
	.danger {
		color: var(--danger);
	}
</style>
