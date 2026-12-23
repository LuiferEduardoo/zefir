<script lang="ts">
	import { t } from '#lib/i18n/i18n.svelte.ts';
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
				error = t('shell.setupInvalidToken');
			else if (e instanceof ApiError && e.status === 409) {
				await goto('/login', { replaceState: true });
				return;
			} else error = errorMessage(e);
		} finally {
			busy = false;
		}
	}
</script>

<svelte:head><title>{t('shell.setupPageTitle')} · Zefir</title></svelte:head>

<h1>{t('shell.setupWelcome')}</h1>
<p class="muted">{t('shell.setupIntro')}</p>
<SetupForm {busy} {error} onSubmit={setup} />
