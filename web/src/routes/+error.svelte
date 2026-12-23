<script lang="ts">
	import { page } from '$app/state';
	import { t } from '#lib/i18n/i18n.svelte.ts';
</script>

<svelte:head><title>{t('error.title')} · Zefir</title></svelte:head>

<main class="stack">
	<h1>{page.status === 404 ? t('error.notFound') : t('error.generic')}</h1>
	<p class="muted break">{page.error?.message ?? t('common.unexpectedError')}</p>
	<p><a href="/">{t('error.back')}</a></p>
</main>

<style>
	main {
		max-width: 36rem;
		margin: 4rem auto;
		padding: 0 1rem;
	}
</style>
