<script lang="ts">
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
	const confirmError = $derived(touched && confirm !== password ? 'The passwords do not match.' : null);

	function submit(event: SubmitEvent) {
		event.preventDefault();
		touched = true;
		if (!setupToken.trim() || validateUsername(username) || validatePassword(password) || confirm !== password) return;
		onSubmit({ setup_token: setupToken.trim(), username: username.trim(), password });
	}
</script>

<form class="stack" onsubmit={submit} novalidate>
	<TextField
		label="Setup token"
		name="setup_token"
		autocomplete="off"
		spellcheck={false}
		required
		hint="Printed once in the server log: WARN … setup token: …"
		error={touched && !setupToken.trim() ? 'The setup token is required.' : null}
		bind:value={setupToken}
	/>
	<TextField
		label="Admin username"
		name="username"
		autocomplete="username"
		required
		hint="Letters, digits, dot, dash and underscore."
		error={usernameError}
		bind:value={username}
	/>
	<TextField
		label="Password"
		name="password"
		type="password"
		autocomplete="new-password"
		required
		minlength={PASSWORD_MIN}
		maxlength={PASSWORD_MAX}
		hint="At least {PASSWORD_MIN} characters."
		error={passwordError}
		bind:value={password}
	/>
	<TextField
		label="Confirm password"
		name="confirm"
		type="password"
		autocomplete="new-password"
		required
		error={confirmError}
		bind:value={confirm}
	/>
	{#if error}<Notice tone="danger">{error}</Notice>{/if}
	<Button type="submit" variant="primary" {busy}>Create admin and sign in</Button>
</form>
