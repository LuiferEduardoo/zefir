<script lang="ts">
	import { page } from '$app/state';
	import Tabs from '#lib/components/molecules/Tabs.svelte';
	import { SETTINGS_NAV } from '#lib/nav.ts';

	let { children } = $props();
</script>

<Tabs items={SETTINGS_NAV} pathname={page.url.pathname} label="Settings" />
{@render children()}
