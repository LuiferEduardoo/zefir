<script lang="ts">
	import { page } from '$app/state';
	import Tabs from '#lib/components/molecules/Tabs.svelte';
	import { t } from '#lib/i18n/i18n.svelte.ts';
	import { SETTINGS_NAV, translateNav } from '#lib/nav.ts';

	let { children } = $props();
</script>

<Tabs items={translateNav(SETTINGS_NAV)} pathname={page.url.pathname} label={t('nav.settings')} />
{@render children()}
