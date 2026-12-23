<script lang="ts">
	import { t } from '#lib/i18n/i18n.svelte.ts';
	import { goto } from '$app/navigation';
	import { ApiError, errorMessage } from '#lib/api/client.ts';
	import LoginForm from '#lib/components/organisms/LoginForm.svelte';
	import { api, session } from '#lib/stores/session.svelte.ts';
	import { onDestroy } from 'svelte';
	import type { PageProps } from './$types';

	let { data }: PageProps = $props();

	let busy = $state(false);
	let error = $state<string | null>(null);
	let retryIn = $state(0);
	let timer: ReturnType<typeof setInterval> | null = null;
	const expired = session.expired;

	function countdown(seconds: number) {
		retryIn = Math.max(1, seconds);
		if (timer) clearInterval(timer);
		timer = setInterval(() => {
			retryIn -= 1;
			if (retryIn <= 0 && timer) {
				clearInterval(timer);
				timer = null;
			}
		}, 1000);
	}

	onDestroy(() => {
		if (timer) clearInterval(timer);
	});

	async function login(credentials: { username: string; password: string }) {
		busy = true;
		error = null;
		try {
			session.set(await api.auth.login(credentials));
			await goto(data.next, { replaceState: true });
		} catch (e) {
			if (e instanceof ApiError && e.status === 401) error = t('shell.loginInvalid');
			else if (e instanceof ApiError && e.status === 429) countdown(e.retryAfter ?? 1);
			else error = errorMessage(e);
		} finally {
			busy = false;
		}
	}
</script>

<svelte:head><title>{t('shell.signIn')} · Zefir</title></svelte:head>

<h1>{t('shell.signIn')}</h1>
<LoginForm
	{busy}
	{error}
	{retryIn}
	notice={expired ? t('shell.sessionEnded') : null}
	onSubmit={login}
/>
