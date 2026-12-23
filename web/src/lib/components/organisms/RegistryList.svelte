<script lang="ts">
	import { t } from '../../i18n/i18n.svelte.ts';
	import type { RegistryCredential } from '../../api/types.ts';
	import Time from '../atoms/Time.svelte';
	import ConfirmButton from '../molecules/ConfirmButton.svelte';

	interface Props {
		credentials: readonly RegistryCredential[];
		busy?: boolean;
		onRemove: (credential: RegistryCredential) => void;
	}

	let { credentials, busy = false, onRemove }: Props = $props();
</script>

{#if credentials.length === 0}
	<p class="muted small">{t('shell.registryEmpty')}</p>
{:else}
	<div class="table-wrap">
		<table>
			<thead>
				<tr>
					<th>{t('shell.colRegistry')}</th>
					<th>{t('shell.username')}</th>
					<th>{t('shell.colUpdated')}</th>
					<th><span class="sr-only">{t('shell.colActions')}</span></th>
				</tr>
			</thead>
			<tbody>
				{#each credentials as credential (credential.host)}
					<tr>
						<td class="mono break">{credential.host}</td>
						<td class="break">{credential.username}</td>
						<td class="small"><Time at={credential.updated_at} /></td>
						<td class="actions">
							<ConfirmButton
								size="sm"
								{busy}
								question={t('shell.registryRemoveQuestion', { host: credential.host })}
								confirmLabel={t('common.remove')}
								onConfirm={() => onRemove(credential)}>{t('common.remove')}</ConfirmButton
							>
						</td>
					</tr>
				{/each}
			</tbody>
		</table>
	</div>
{/if}

<style>
	.actions {
		text-align: right;
	}
</style>
