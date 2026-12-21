<script lang="ts">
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
	<TextField label="Username" name="username" autocomplete="username" required bind:value={username} />
	<TextField
		label="Password"
		name="password"
		type="password"
		autocomplete="current-password"
		required
		bind:value={password}
	/>
	{#if retryIn > 0}
		<Notice tone="warning">Too many failed attempts. Try again in {retryIn} s.</Notice>
	{:else if error}
		<Notice tone="danger">{error}</Notice>
	{/if}
	<Button type="submit" variant="primary" {busy} disabled={retryIn > 0 || !username.trim() || !password}>
		Sign in
	</Button>
</form>
