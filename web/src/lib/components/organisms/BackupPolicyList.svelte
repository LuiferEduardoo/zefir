<script lang="ts">
	import type { BackupDestination, BackupPolicy } from '../../api/types.ts';
	import { databaseName, LOCAL, scheduleText } from '../../backups.ts';
	import { formatTimestamp } from '../../format.ts';
	import { t, tv } from '../../i18n/i18n.svelte.ts';
	import Button from '../atoms/Button.svelte';
	import ConfirmButton from '../molecules/ConfirmButton.svelte';

	interface Props {
		policies: readonly BackupPolicy[];
		destinations: readonly BackupDestination[];
		busy?: boolean;
		onRun?: (policy: BackupPolicy) => void;
		onEdit?: (policy: BackupPolicy) => void;
		onRemove?: (policy: BackupPolicy) => void;
	}

	let { policies, destinations, busy = false, onRun, onEdit, onRemove }: Props = $props();

	const actions = $derived(!!(onRun || onEdit || onRemove));

	function destinationName(id: string): string {
		if (id === LOCAL) return t('backups.localDisk');
		return destinations.find((d) => d.id === id)?.name ?? t('backups.destinationGone');
	}
</script>

{#if policies.length === 0}
	<p class="muted small">{t('backups.noPolicies')}</p>
{:else}
	<div class="table-wrap">
		<table>
			<thead>
				<tr>
					<th>{t('backups.colDatabase')}</th>
					<th>{t('backups.destination')}</th>
					<th>{t('backups.colSchedule')}</th>
					<th>{t('backups.colNextRun')}</th>
					<th>{t('backups.colKeep')}</th>
					{#if actions}<th><span class="sr-only">{t('shell.colActions')}</span></th>{/if}
				</tr>
			</thead>
			<tbody>
				{#each policies as policy (policy.id)}
					<tr>
						<td class="break">
							{databaseName(policy.database)}
							<div class="small muted">{tv('backups.engine', policy.engine)} · <span class="mono">{policy.username}</span></div>
						</td>
						<td class="break">{destinationName(policy.destination)}</td>
						<td class="small">{scheduleText(policy.schedule)}</td>
						<!-- On the viewer's clock. -->
						<td class="small">{formatTimestamp(policy.next_run_at)}</td>
						<td class="small">{policy.schedule === 'manual' ? '—' : policy.keep}</td>
						{#if actions}
							<td>
								<div class="actions">
									{#if onRun}<Button size="sm" variant="primary" {busy} onclick={() => onRun(policy)}>{t('backups.runNow')}</Button>{/if}
									{#if onEdit}<Button size="sm" {busy} onclick={() => onEdit(policy)}>{t('common.edit')}</Button>{/if}
									{#if onRemove}
										<ConfirmButton
											size="sm"
											{busy}
											question={t('backups.removePolicyQuestion')}
											confirmLabel={t('common.remove')}
											onConfirm={() => onRemove(policy)}>{t('common.remove')}</ConfirmButton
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
	.actions {
		display: flex;
		flex-wrap: wrap;
		justify-content: flex-end;
		gap: 0.4rem;
	}
</style>
