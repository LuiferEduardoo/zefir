<script lang="ts">
	import { page } from '$app/state';
</script>

<svelte:head><title>Error · Zefir</title></svelte:head>

<main class="stack">
	<h1>{page.status === 404 ? 'Page not found' : 'Something went wrong'}</h1>
	<p class="muted break">{page.error?.message ?? 'Unexpected error.'}</p>
	<p><a href="/">Back to the overview</a></p>
</main>

<style>
	main {
		max-width: 36rem;
		margin: 4rem auto;
		padding: 0 1rem;
	}
</style>
