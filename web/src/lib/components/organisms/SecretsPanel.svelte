<script lang="ts">
	import type { MaskedSecret } from '../../api/types.ts';
	import { t, tv } from '../../i18n/i18n.svelte.ts';
	import { validateEnvKey } from '../../validation.ts';
	import Badge from '../atoms/Badge.svelte';
	import Button from '../atoms/Button.svelte';
	import Time from '../atoms/Time.svelte';
	import ConfirmButton from '../molecules/ConfirmButton.svelte';
	import Notice from '../molecules/Notice.svelte';

	interface Props {
		secrets: readonly MaskedSecret[];
		scope: 'project' | 'service';
		busy: boolean;
		error: string | null;
		/**
		 * Resolves to true once saved (the form then forgets the value). Without
		 * it (the user may not change secrets) there is no form.
		 */
		onSet?: (key: string, value: string) => Promise<boolean>;
		onDelete?: (key: string) => void;
	}

	let { secrets, scope, busy, error, onSet, onDelete }: Props = $props();

	const uid = $props.id();
	let key = $state('');
	let value = $state('');
	let touched = $state(false);
	const keyError = $derived(touched ? validateEnvKey(key.trim()) : null);
	const exists = $derived(secrets.some((s) => s.key === key.trim()));

	async function submit(event: SubmitEvent) {
		event.preventDefault();
		touched = true;
		if (!onSet || validateEnvKey(key.trim()) || !value) return;
		if (await onSet(key.trim(), value)) {
			key = '';
			value = '';
			touched = false;
		}
	}
</script>

<div class="stack">
	<p class="small muted">
		{t('workloads.secretsEncrypted')}
		{scope === 'service' ? t('workloads.secretsServiceOverride') : t('workloads.secretsProjectShared')}
		{t('workloads.secretsNextDeployment')}
	</p>
	{#if secrets.length === 0}
		<p class="small muted">{scope === 'service' ? t('workloads.noServiceSecrets') : t('workloads.noProjectSecrets')}</p>
	{:else}
		<div class="table-wrap">
			<table>
				<thead
					><tr
						><th>{t('workloads.key')}</th><th>{t('workloads.value')}</th><th>{t('workloads.updated')}</th><th
							><span class="sr-only">{t('workloads.actions')}</span></th
						></tr
					></thead
				>
				<tbody>
					{#each secrets as secret (secret.key)}
						<tr>
							<td class="mono break">{secret.key} {#if secret.scope !== scope}<Badge>{tv('workloads.secretScope', secret.scope)}</Badge>{/if}</td>
							<td class="mono muted">{secret.value}</td>
							<td class="small"><Time at={secret.updated_at} /></td>
							<td class="actions">
								{#if onDelete}
									<ConfirmButton size="sm" question={t('workloads.deleteKeyQuestion', { key: secret.key })}
										confirmLabel={t('common.delete')}
										onConfirm={() => onDelete(secret.key)}
									>
										{t('common.delete')}
									</ConfirmButton>
								{/if}
							</td>
						</tr>
					{/each}
				</tbody>
			</table>
		</div>
	{/if}
	{#if onSet}
		<form class="set" onsubmit={submit} novalidate autocomplete="off">
			<div class="field">
				<label for="secret-key-{uid}">{t('workloads.key')}</label>
				<input id="secret-key-{uid}" class="mono" placeholder="DATABASE_URL" spellcheck="false" bind:value={key} aria-invalid={keyError ? true : undefined} />
			</div>
			<div class="field">
				<label for="secret-value-{uid}">{t('workloads.value')}</label>
				<input id="secret-value-{uid}" type="password" autocomplete="new-password" placeholder={t('workloads.writeOnly')} bind:value />
			</div>
			<Button type="submit" variant="primary" {busy} disabled={!key.trim() || !value}>
				{exists ? t('workloads.replaceSecret') : t('workloads.setSecret')}
			</Button>
		</form>
		{#if keyError}<Notice tone="danger">{keyError}</Notice>{/if}
	{/if}
	{#if error}<Notice tone="danger">{error}</Notice>{/if}
</div>

<style>
	.set {
		display: grid;
		grid-template-columns: minmax(0, 1fr) minmax(0, 1.5fr) auto;
		gap: 0.5rem;
		align-items: end;
	}
	.field {
		display: flex;
		flex-direction: column;
		gap: 0.3rem;
	}
	label {
		font-size: 0.85rem;
		font-weight: 600;
	}
	.actions {
		text-align: right;
	}
	@media (max-width: 560px) {
		.set {
			grid-template-columns: minmax(0, 1fr);
		}
	}
</style>
