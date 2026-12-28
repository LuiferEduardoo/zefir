<script lang="ts">
	import type { BackupDestination, BackupDestinationBody } from '../../api/types.ts';
	import { destinationBody, destinationDraft, needsSecret } from '../../backups.ts';
	import { t } from '../../i18n/i18n.svelte.ts';
	import Button from '../atoms/Button.svelte';
	import Notice from '../molecules/Notice.svelte';
	import TextField from '../molecules/TextField.svelte';

	interface Props {
		/** The destination being edited; a new one without it. */
		saved?: BackupDestination;
		busy: boolean;
		error: string | null;
		/** Resolves to true once saved. */
		onSubmit: (body: BackupDestinationBody) => Promise<boolean>;
		onCancel?: () => void;
	}

	let { saved, busy, error, onSubmit, onCancel }: Props = $props();

	// svelte-ignore state_referenced_locally
	let draft = $state(destinationDraft(saved));
	let errors = $state<Record<string, string>>({});
	const secretOptional = $derived(!needsSecret(draft, saved));

	async function submit(event: SubmitEvent) {
		event.preventDefault();
		const result = destinationBody(draft, saved);
		errors = result.errors;
		if (!result.body) return;
		const done = await onSubmit(result.body);
		// The secret never outlives a submission, saved or not.
		if (done && !saved) draft = destinationDraft();
		else draft.secretAccessKey = '';
	}
</script>

<form class="stack" onsubmit={submit} novalidate autocomplete="off">
	<div class="grid">
		<TextField label={t('backups.name')} error={errors.name} bind:value={draft.name} />
		<TextField
			label={t('backups.endpoint')}
			class="mono"
			placeholder="https://s3.eu-central-1.amazonaws.com"
			spellcheck="false"
			hint={t('backups.endpointHint')}
			error={errors.endpoint}
			bind:value={draft.endpoint}
		/>
		<TextField label={t('backups.region')} class="mono" placeholder="auto" spellcheck="false" bind:value={draft.region} />
		<TextField label={t('backups.bucket')} class="mono" spellcheck="false" error={errors.bucket} bind:value={draft.bucket} />
		<TextField
			label="{t('backups.prefix')} ({t('common.optional')})"
			class="mono"
			placeholder="zefir"
			spellcheck="false"
			bind:value={draft.prefix}
		/>
		<TextField
			label={t('backups.accessKeyId')}
			class="mono"
			spellcheck="false"
			hint={t('backups.accessHint')}
			error={errors.accessKeyId}
			bind:value={draft.accessKeyId}
		/>
		<TextField
			label={t('backups.secretAccessKey')}
			type="password"
			autocomplete="new-password"
			placeholder={t('shell.writeOnly')}
			hint={secretOptional ? t('backups.secretKept') : undefined}
			error={errors.secretAccessKey}
			bind:value={draft.secretAccessKey}
		/>
	</div>
	<label class="row small"><input type="checkbox" bind:checked={draft.virtualHost} /> {t('backups.virtualHost')}</label>
	{#if error}<Notice tone="danger">{error}</Notice>{/if}
	<div class="row">
		<Button type="submit" variant="primary" {busy}>{t('common.save')}</Button>
		{#if onCancel}<Button variant="ghost" onclick={onCancel}>{t('common.cancel')}</Button>{/if}
	</div>
</form>
