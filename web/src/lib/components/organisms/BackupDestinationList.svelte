<script lang="ts">
	import type { BackupDestination } from '../../api/types.ts';
	import { t } from '../../i18n/i18n.svelte.ts';
	import Button from '../atoms/Button.svelte';
	import ConfirmButton from '../molecules/ConfirmButton.svelte';

	interface Props {
		destinations: readonly BackupDestination[];
		busy?: boolean;
		onEdit: (destination: BackupDestination) => void;
		onRemove: (destination: BackupDestination) => void;
	}

	let { destinations, busy = false, onEdit, onRemove }: Props = $props();
</script>

{#if destinations.length === 0}
	<p class="muted small">{t('backups.noDestinations')}</p>
{:else}
	<div class="table-wrap">
		<table>
			<thead>
				<tr>
					<th>{t('backups.name')}</th>
					<th>{t('backups.endpoint')}</th>
					<th>{t('backups.bucket')}</th>
					<th>{t('backups.accessKeyId')}</th>
					<th><span class="sr-only">{t('shell.colActions')}</span></th>
				</tr>
			</thead>
			<tbody>
				{#each destinations as destination (destination.id)}
					<tr>
						<td class="break">{destination.name}</td>
						<td class="mono small break">
							{destination.endpoint}
							<div class="muted">{destination.region}</div>
						</td>
						<td class="mono small break">{destination.bucket}{destination.prefix ? `/${destination.prefix}` : ''}</td>
						<td class="mono small break">{destination.access_key_id}</td>
						<td>
							<div class="actions">
								<Button size="sm" {busy} onclick={() => onEdit(destination)}>{t('common.edit')}</Button>
								<ConfirmButton
									size="sm"
									{busy}
									question={t('backups.removeDestinationQuestion', { name: destination.name })}
									confirmLabel={t('common.remove')}
									onConfirm={() => onRemove(destination)}>{t('common.remove')}</ConfirmButton
								>
							</div>
						</td>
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
