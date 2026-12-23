<script lang="ts">
	import '#lib/styles/global.css';
	import { i18n } from '#lib/i18n/i18n.svelte.ts';
	import { theme } from '#lib/stores/theme.svelte.ts';
	import { onMount } from 'svelte';

	let { children } = $props();

	onMount(() => {
		theme.init();
		i18n.init();
	});
</script>

{@render children()}
