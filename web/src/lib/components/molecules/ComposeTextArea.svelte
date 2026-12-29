<script lang="ts">
	import { t } from '../../i18n/i18n.svelte.ts';

	interface Props {
		label: string;
		value: string;
		hint?: string;
		error?: string;
		rows?: number;
		placeholder?: string;
		/** File name endings the chooser offers. */
		accept?: string;
	}

	let { label, value = $bindable(), hint, error, rows = 4, placeholder, accept }: Props = $props();

	const uid = $props.id();

	/** Reads the chosen file here; it is sent only with the form. */
	async function choose(event: Event & { currentTarget: HTMLInputElement }) {
		const input = event.currentTarget;
		const file = input.files?.[0];
		if (file) value = await file.text();
		// Choosing the same file again reads it again.
		input.value = '';
	}
</script>

<div class="field">
	<label for="text-{uid}">{label}</label>
	<input type="file" {accept} aria-label={t('compose.chooseFile', { name: label })} onchange={choose} />
	<textarea
		id="text-{uid}"
		class="mono"
		{rows}
		{placeholder}
		spellcheck="false"
		autocomplete="off"
		autocapitalize="off"
		wrap="off"
		bind:value
		aria-invalid={error ? true : undefined}
		aria-describedby={hint || error ? `help-${uid}` : undefined}></textarea>
	{#if error}
		<span id="help-{uid}" class="help error">{error}</span>
	{:else if hint}
		<span id="help-{uid}" class="help">{hint}</span>
	{/if}
</div>

<style>
	.field {
		display: flex;
		flex-direction: column;
		gap: 0.3rem;
		min-width: 0;
	}
	label {
		font-size: 0.85rem;
		font-weight: 600;
	}
	input {
		font-size: 0.8rem;
		max-width: 100%;
	}
	textarea {
		font-size: 0.85rem;
		resize: vertical;
	}
	textarea[aria-invalid='true'] {
		border-color: var(--danger);
	}
	.help {
		font-size: 0.8rem;
		color: var(--text-muted);
	}
	.error {
		color: var(--danger);
	}
</style>
