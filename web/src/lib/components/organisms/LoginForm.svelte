<script lang="ts">
	import { t } from '../../i18n/i18n.svelte.ts';
	import Button from '../atoms/Button.svelte';
	import Notice from '../molecules/Notice.svelte';
	import PasswordField from '../molecules/PasswordField.svelte';
	import TextField from '../molecules/TextField.svelte';

	interface Props {
		busy: boolean;
		error: string | null;
		/** Seconds until login attempts are accepted again (429), or 0. */
		retryIn: number;
		notice?: string | null;
		onSubmit: (credentials: { username: string; password: string }) => void;
	}

	let { busy, error, retryIn, notice = null, onSubmit }: Props = $props();

	let username = $state('');
	let password = $state('');
	let revealed = $state(false);
	let touched = $state(false);

	function submit(event: SubmitEvent) {
		event.preventDefault();
		// Password managers may fill the inputs without `input` events: read the
		// form itself. For the same reason the button is never disabled for
		// looking empty.
		const data = new FormData(event.currentTarget as HTMLFormElement);
		username = String(data.get('username') ?? '').trim();
		password = String(data.get('password') ?? '');
		touched = true;
		// Managers offer to save a password only from a password input.
		revealed = false;
		if (busy || retryIn > 0 || !username || !password) return;
		onSubmit({ username, password });
	}
</script>

<form class="stack" method="post" onsubmit={submit} novalidate>
	{#if notice}<Notice tone="info">{notice}</Notice>{/if}
	<!-- Conventional ids, names and autocomplete tokens: how password managers find the fields. -->
	<TextField
		id="username"
		label={t('shell.username')}
		name="username"
		autocomplete="username"
		autocapitalize="none"
		spellcheck={false}
		autofocus
		required
		error={touched && !username.trim() ? t('shell.usernameRequired') : null}
		bind:value={username}
	/>
	<PasswordField
		id="password"
		label={t('shell.password')}
		name="password"
		autocomplete="current-password"
		required
		error={touched && !password ? t('shell.passwordRequired') : null}
		bind:value={password}
		bind:revealed
	/>
	{#if retryIn > 0}
		<Notice tone="warning">{t('shell.tooManyAttempts', { seconds: retryIn })}</Notice>
	{:else if error}
		<Notice tone="danger">{error}</Notice>
	{/if}
	<Button type="submit" variant="primary" {busy} disabled={retryIn > 0}>
		{t('shell.signIn')}
	</Button>
</form>
