<script lang="ts">
	import { t } from '../../i18n/i18n.svelte.ts';
	import Button from '../atoms/Button.svelte';
	import Notice from '../molecules/Notice.svelte';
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

	function submit(event: SubmitEvent) {
		event.preventDefault();
		onSubmit({ username: username.trim(), password });
	}
</script>

<form class="stack" onsubmit={submit} novalidate>
	{#if notice}<Notice tone="info">{notice}</Notice>{/if}
	<TextField label={t('shell.username')} name="username" autocomplete="username" required bind:value={username} />
	<TextField
		label={t('shell.password')}
		name="password"
		type="password"
		autocomplete="current-password"
		required
		bind:value={password}
	/>
	{#if retryIn > 0}
		<Notice tone="warning">{t('shell.tooManyAttempts', { seconds: retryIn })}</Notice>
	{:else if error}
		<Notice tone="danger">{error}</Notice>
	{/if}
	<Button type="submit" variant="primary" {busy} disabled={retryIn > 0 || !username.trim() || !password}>
		{t('shell.signIn')}
	</Button>
</form>
