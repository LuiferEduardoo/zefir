<script lang="ts">
	import type { Backup } from '../../api/types.ts';
	import { backupPlace, backupState, backupTone, databaseName, isBackupActive } from '../../backups.ts';
	import { formatBytes } from '../../format.ts';
	import { t, tv } from '../../i18n/i18n.svelte.ts';
	import Badge from '../atoms/Badge.svelte';
	import Button from '../atoms/Button.svelte';
	import Time from '../atoms/Time.svelte';
	import ConfirmButton from '../molecules/ConfirmButton.svelte';

	interface Props {
		backups: readonly Backup[];
		showService?: boolean;
		busy?: boolean;
		empty?: string;
		/** Without these there is no action column. */
		onRestore?: (backup: Backup) => void;
		onDelete?: (backup: Backup) => void;
		onForget?: (backup: Backup) => void;
	}

	let { backups, showService = false, busy = false, empty, onRestore, onDelete, onForget }: Props = $props();

	const actions = $derived(!!(onRestore || onDelete || onForget));

	function servicePath(backup: Backup): string {
		return `/projects/${encodeURIComponent(backup.project)}/services/${encodeURIComponent(backup.service)}/backups`;
	}
</script>

{#if backups.length === 0}
	<p class="muted small">{empty ?? t('backups.empty')}</p>
{:else}
	<div class="table-wrap">
		<table>
			<thead>
				<tr>
					{#if showService}<th>{t('workloads.service')}</th>{/if}
					<th>{t('backups.colDatabase')}</th>
					<th>{t('backups.colKind')}</th>
					<th>{t('workloads.status')}</th>
					<th>{t('backups.colSize')}</th>
					<th>{t('backups.colWhere')}</th>
					<th>{t('shell.colCreated')}</th>
					{#if actions}<th><span class="sr-only">{t('shell.colActions')}</span></th>{/if}
				</tr>
			</thead>
			<tbody>
				{#each backups as backup (backup.id)}
					<tr>
						{#if showService}
							<td><a href={servicePath(backup)}>{backup.project}/{backup.service}</a></td>
						{/if}
						<td class="break">
							{databaseName(backup.database)}
							<div class="small muted">{tv('backups.engine', backup.engine)}</div>
						</td>
						<td class="small">
							{tv('backups.kind', backup.kind)}
							{#if backup.requested_by}<div class="muted break">{t('git.by', { author: backup.requested_by })}</div>{/if}
						</td>
						<td>
							<Badge tone={backup.deleting ? 'warning' : backupTone(backup)}>{backupState(backup)}</Badge>
							{#if backup.delete_error}
								<div class="small error break">{t('backups.deleteFailed', { error: backup.delete_error })}</div>
							{:else if backup.error}
								<div class="small error break">{backup.error}</div>
							{/if}
						</td>
						<td class="small">{backup.size === null ? '—' : formatBytes(backup.size)}</td>
						<td class="small break">{backupPlace(backup)}</td>
						<td class="small"><Time at={backup.created_at} /></td>
						{#if actions}
							<td>
								<div class="actions">
									{#if onRestore && backup.restorable && !backup.deleting}
										<Button size="sm" {busy} onclick={() => onRestore(backup)}>{t('backups.restore')}</Button>
									{/if}
									{#if onDelete && !isBackupActive(backup) && !backup.deleting}
										<ConfirmButton
											size="sm"
											{busy}
											question={t('backups.deleteQuestion')}
											confirmLabel={t('common.delete')}
											onConfirm={() => onDelete(backup)}>{t('common.delete')}</ConfirmButton
										>
									{/if}
									{#if onForget && backup.deleting}
										<ConfirmButton
											size="sm"
											{busy}
											question={t('backups.forgetQuestion')}
											confirmLabel={t('backups.forget')}
											onConfirm={() => onForget(backup)}>{t('backups.forget')}</ConfirmButton
										>
									{/if}
								</div>
							</td>
						{/if}
					</tr>
				{/each}
			</tbody>
		</table>
	</div>
{/if}

<style>
	.error {
		color: var(--danger);
	}
	.actions {
		display: flex;
		flex-wrap: wrap;
		justify-content: flex-end;
		gap: 0.4rem;
	}
</style>
