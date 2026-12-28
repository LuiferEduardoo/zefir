<script lang="ts">
	import type { UpdateMode, UpdateSettings } from '../../api/types.ts';
	import { t } from '../../i18n/i18n.svelte.ts';
	import { settingsErrors } from '../../updates.ts';
	import Button from '../atoms/Button.svelte';
	import Notice from '../molecules/Notice.svelte';
	import TextField from '../molecules/TextField.svelte';

	interface Props {
		settings: UpdateSettings;
		busy: boolean;
		error: string | null;
		disabled?: boolean;
		onSubmit: (settings: UpdateSettings) => void;
	}

	let { settings, busy, error, disabled = false, onSubmit }: Props = $props();

	const MODES: readonly UpdateMode[] = ['automatic', 'notify', 'off'];
	// Edited copies of the saved settings (the form starts from them).
	// svelte-ignore state_referenced_locally
	let mode = $state<UpdateMode>(settings.mode);
	// svelte-ignore state_referenced_locally
	let start = $state(settings.window.start);
	// svelte-ignore state_referenced_locally
	let end = $state(settings.window.end);
	let errors = $state<ReturnType<typeof settingsErrors>>({});

	function submit(event: SubmitEvent) {
		event.preventDefault();
		const next: UpdateSettings = { mode, window: { start: start.trim(), end: end.trim() } };
		errors = settingsErrors(next);
		if (Object.keys(errors).length === 0) onSubmit(next);
	}
</script>

<form class="stack" onsubmit={submit} novalidate>
	<fieldset {disabled}>
		<legend>{t('updates.mode')}</legend>
		{#each MODES as option (option)}
			<label class="choice">
				<input type="radio" name="mode" value={option} bind:group={mode} />
				<span>
					<strong>{t(`updates.mode.${option}`)}</strong>
					<span class="small muted">{t(`updates.modeHelp.${option}`)}</span>
				</span>
			</label>
		{/each}
	</fieldset>
	<div class="grid">
		<TextField
			label={t('updates.windowStart')}
			class="mono"
			placeholder="03:00"
			inputmode="numeric"
			{disabled}
			error={errors.start ? t(errors.start) : null}
			bind:value={start}
		/>
		<TextField
			label={t('updates.windowEnd')}
			class="mono"
			placeholder="05:00"
			inputmode="numeric"
			{disabled}
			hint={t('updates.windowHelp')}
			error={errors.end ? t(errors.end) : null}
			bind:value={end}
		/>
	</div>
	{#if error}<Notice tone="danger">{error}</Notice>{/if}
	{#if !disabled}
		<div><Button type="submit" variant="primary" {busy}>{t('updates.save')}</Button></div>
	{/if}
</form>

<style>
	fieldset {
		border: 0;
		padding: 0;
		margin: 0;
		display: flex;
		flex-direction: column;
		gap: 0.5rem;
	}
	legend {
		font-weight: 600;
		margin-bottom: 0.25rem;
	}
	.choice {
		display: flex;
		gap: 0.5rem;
		align-items: flex-start;
	}
	.choice span {
		display: flex;
		flex-direction: column;
	}
	.grid {
		display: grid;
		grid-template-columns: repeat(auto-fit, minmax(12rem, 1fr));
		gap: 0.75rem;
	}
</style>
