<script lang="ts">
	// Inline editor of a project's display name. An empty name removes it (the
	// slug is shown again); the slug itself never changes.
	import { t } from '../../i18n/i18n.svelte.ts';
	import { DISPLAY_NAME_MAX, validateDisplayName } from '../../validation.ts';
	import Button from '../atoms/Button.svelte';
	import Notice from '../molecules/Notice.svelte';
	import TextField from '../molecules/TextField.svelte';

	interface Props {
		/** The project's slug. */
		name: string;
		/** The current display name. */
		value: string | null | undefined;
		busy: boolean;
		error: string | null;
		/** Saves the trimmed name, or `null` to remove it. */
		onSave: (displayName: string | null) => void;
		onCancel: () => void;
	}

	let { name, value, busy, error, onSave, onCancel }: Props = $props();

	// The form starts from the current name and is edited locally.
	// svelte-ignore state_referenced_locally
	let draft = $state(value ?? '');
	const draftError = $derived(validateDisplayName(draft));

	function submit(event: SubmitEvent) {
		event.preventDefault();
		if (draftError) return;
		const trimmed = draft.trim();
		onSave(trimmed ? trimmed : null);
	}
</script>

<form class="stack" onsubmit={submit} novalidate>
	<div class="grid">
		<TextField
			label={t('workloads.displayName')}
			maxlength={DISPLAY_NAME_MAX}
			placeholder={name}
			hint={t('workloads.displayNameHint', { name })}
			error={draftError}
			bind:value={draft}
		/>
	</div>
	{#if error}<Notice tone="danger">{error}</Notice>{/if}
	<div class="row">
		<Button type="submit" variant="primary" {busy}>{t('common.save')}</Button>
		<Button onclick={onCancel}>{t('common.cancel')}</Button>
	</div>
</form>
