<script lang="ts">
	import { t } from '../../i18n/i18n.svelte.ts';
	import { PASSWORD_MAX, PASSWORD_MIN, validatePassword, validateUsername } from '../../validation.ts';
	import Button from '../atoms/Button.svelte';
	import Notice from '../molecules/Notice.svelte';
	import TextField from '../molecules/TextField.svelte';

	interface Props {
		busy: boolean;
		error: string | null;
		onSubmit: (body: { setup_token: string; username: string; password: string }) => void;
	}

	let { busy, error, onSubmit }: Props = $props();

	let setupToken = $state('');
	let username = $state('admin');
	let password = $state('');
	let confirm = $state('');
	let touched = $state(false);

	const usernameError = $derived(touched ? validateUsername(username) : null);
	const passwordError = $derived(touched ? validatePassword(password) : null);
	const confirmError = $derived(touched && confirm !== password ? t('shell.passwordsMismatch') : null);

	function submit(event: SubmitEvent) {
		event.preventDefault();
		touched = true;
		if (!setupToken.trim() || validateUsername(username) || validatePassword(password) || confirm !== password) return;
		onSubmit({ setup_token: setupToken.trim(), username: username.trim(), password });
	}
</script>

<form class="stack" onsubmit={submit} novalidate>
	<TextField
		label={t('shell.setupToken')}
		name="setup_token"
		autocomplete="off"
		spellcheck={false}
		required
		hint={t('shell.setupTokenHint')}
		error={touched && !setupToken.trim() ? t('shell.setupTokenRequired') : null}
		bind:value={setupToken}
	/>
	<TextField
		label={t('shell.adminUsername')}
		name="username"
		autocomplete="username"
		required
		hint={t('shell.usernameHint')}
		error={usernameError}
		bind:value={username}
	/>
	<TextField
		label={t('shell.password')}
		name="password"
		type="password"
		autocomplete="new-password"
		required
		minlength={PASSWORD_MIN}
		maxlength={PASSWORD_MAX}
		hint={t('shell.passwordHint', { min: PASSWORD_MIN })}
		error={passwordError}
		bind:value={password}
	/>
	<TextField
		label={t('shell.confirmPassword')}
		name="confirm"
		type="password"
		autocomplete="new-password"
		required
		error={confirmError}
		bind:value={confirm}
	/>
	{#if error}<Notice tone="danger">{error}</Notice>{/if}
	<Button type="submit" variant="primary" {busy}>{t('shell.setupSubmit')}</Button>
</form>
