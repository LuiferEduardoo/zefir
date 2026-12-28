<script lang="ts">
	import { page } from '$app/state';
	import type { Scope } from '#lib/api/types.ts';
	import Tabs from '#lib/components/molecules/Tabs.svelte';
	import ScopeGate from '#lib/components/organisms/ScopeGate.svelte';
	import { t } from '#lib/i18n/i18n.svelte.ts';
	import { SETTINGS_NAV, translateNav, visibleNav } from '#lib/nav.ts';
	import { session } from '#lib/stores/session.svelte.ts';

	let { children } = $props();

	const can = (scope: Scope) => session.can(scope);
</script>

<Tabs items={translateNav(visibleNav(SETTINGS_NAV, can))} pathname={page.url.pathname} label={t('nav.settings')} />
<ScopeGate pathname={page.url.pathname} {can} {children} />
