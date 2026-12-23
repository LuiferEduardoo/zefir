<script lang="ts">
	import { t } from '../../i18n/i18n.svelte.ts';
	import { PASSWORD_MIN, validatePassword } from '../../validation.ts';
	import Button from '../atoms/Button.svelte';
	import Notice from '../molecules/Notice.svelte';
	import TextField from '../molecules/TextField.svelte';

	interface Props {
		busy: boolean;
		error: string | null;
		/** Resolves to true once changed (the form then resets). */
		onSubmit: (body: { current_password: string; new_password: string }) => Promise<boolean>;
	}

	let { busy, error, onSubmit }: Props = $props();

	let current = $state('');
	let next = $state('');
	let confirm = $state('');
	let touched = $state(false);

	async function submit(event: SubmitEvent) {
		event.preventDefault();
		touched = true;
		if (!current || validatePassword(next) || next !== confirm) return;
		if (await onSubmit({ current_password: current, new_password: next })) {
			current = next = confirm = '';
			touched = false;
		}
	}
</script>

<form class="stack" onsubmit={submit} novalidate>
	<div class="grid">
		<TextField
			label={t('shell.currentPassword')}
			type="password"
			autocomplete="current-password"
			error={touched && !current ? t('common.required') : null}
			bind:value={current}
		/>
		<TextField
			label={t('shell.newPassword')}
			type="password"
			autocomplete="new-password"
			hint={t('shell.passwordHint', { min: PASSWORD_MIN })}
			error={touched ? validatePassword(next) : null}
			bind:value={next}
		/>
		<TextField
			label={t('shell.confirmNewPassword')}
			type="password"
			autocomplete="new-password"
			error={touched && confirm !== next ? t('shell.passwordsMismatch') : null}
			bind:value={confirm}
		/>
	</div>
	{#if error}<Notice tone="danger">{error}</Notice>{/if}
	<div><Button type="submit" variant="primary" {busy}>{t('shell.changePassword')}</Button></div>
</form>
