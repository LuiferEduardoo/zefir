<script lang="ts">
	import { goto } from '$app/navigation';
	import { ApiError, errorMessage } from '#lib/api/client.ts';
	import SetupForm from '#lib/components/organisms/SetupForm.svelte';
	import { api, session } from '#lib/stores/session.svelte.ts';

	let busy = $state(false);
	let error = $state<string | null>(null);

	async function setup(body: { setup_token: string; username: string; password: string }) {
		busy = true;
		error = null;
		try {
			session.set(await api.auth.setup(body));
			await goto('/', { replaceState: true });
		} catch (e) {
			if (e instanceof ApiError && e.status === 401)
				error = 'Invalid setup token. Copy the latest one from the server log (a restart logs a new one).';
			else if (e instanceof ApiError && e.status === 409) {
				await goto('/login', { replaceState: true });
				return;
			} else error = errorMessage(e);
		} finally {
			busy = false;
		}
	}
</script>

<svelte:head><title>First-run setup · Zefir</title></svelte:head>

<h1>Welcome</h1>
<p class="muted">
	Create the first administrator. The server printed a one-time setup token in its log when it started.
</p>
<SetupForm {busy} {error} onSubmit={setup} />
