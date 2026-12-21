<script lang="ts">
	import '#lib/styles/global.css';
	import { theme } from '#lib/stores/theme.svelte.ts';
	import { onMount } from 'svelte';

	let { children } = $props();

	onMount(() => theme.init());
</script>

{@render children()}
