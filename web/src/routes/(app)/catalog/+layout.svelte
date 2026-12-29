<script lang="ts">
	import { page } from '$app/state';
	import ScopeGate from '#lib/components/organisms/ScopeGate.svelte';
	import { session } from '#lib/stores/session.svelte.ts';

	let { children } = $props();
</script>

<ScopeGate pathname={page.url.pathname} can={(scope) => session.can(scope)} {children} />
