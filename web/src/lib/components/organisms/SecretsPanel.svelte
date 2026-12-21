<script lang="ts">
	import type { MaskedSecret } from '../../api/types.ts';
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
		/** Resolves to true once saved (the form then forgets the value). */
		onSet: (key: string, value: string) => Promise<boolean>;
		onDelete: (key: string) => void;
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
		if (validateEnvKey(key.trim()) || !value) return;
		if (await onSet(key.trim(), value)) {
			key = '';
			value = '';
			touched = false;
		}
	}
</script>

<div class="stack">
	<p class="small muted">
		Values are encrypted at rest and never shown again after saving.
		{scope === 'service'
			? 'Service secrets override project secrets with the same key.'
			: 'Every service of the project can reference them.'}
		New values take effect at the next deployment.
	</p>
	{#if secrets.length === 0}
		<p class="small muted">No {scope} secrets.</p>
	{:else}
		<div class="table-wrap">
			<table>
				<thead><tr><th>Key</th><th>Value</th><th>Updated</th><th><span class="sr-only">Actions</span></th></tr></thead>
				<tbody>
					{#each secrets as secret (secret.key)}
						<tr>
							<td class="mono break">{secret.key} {#if secret.scope !== scope}<Badge>{secret.scope}</Badge>{/if}</td>
							<td class="mono muted">{secret.value}</td>
							<td class="small"><Time at={secret.updated_at} /></td>
							<td class="actions">
								<ConfirmButton size="sm" question="Delete {secret.key}?" confirmLabel="Delete" onConfirm={() => onDelete(secret.key)}>
									Delete
								</ConfirmButton>
							</td>
						</tr>
					{/each}
				</tbody>
			</table>
		</div>
	{/if}
	<form class="set" onsubmit={submit} novalidate autocomplete="off">
		<div class="field">
			<label for="secret-key-{uid}">Key</label>
			<input id="secret-key-{uid}" class="mono" placeholder="DATABASE_URL" spellcheck="false" bind:value={key} aria-invalid={keyError ? true : undefined} />
		</div>
		<div class="field">
			<label for="secret-value-{uid}">Value</label>
			<input id="secret-value-{uid}" type="password" autocomplete="new-password" placeholder="write-only" bind:value />
		</div>
		<Button type="submit" variant="primary" {busy} disabled={!key.trim() || !value}>
			{exists ? 'Replace secret' : 'Set secret'}
		</Button>
	</form>
	{#if keyError}<Notice tone="danger">{keyError}</Notice>{/if}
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
