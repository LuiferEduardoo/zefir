<script lang="ts">
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import { ApiError } from '#lib/api/client.ts';
	import AppShell from '#lib/components/organisms/AppShell.svelte';
	import { NAV_GROUPS, translateNavGroups } from '#lib/nav.ts';
	import { activity } from '#lib/stores/activity.svelte.ts';
	import { clock } from '#lib/stores/clock.svelte.ts';
	import { live } from '#lib/stores/live.svelte.ts';
	import { projectNames } from '#lib/stores/projects.svelte.ts';
	import { api, loginUrl, session } from '#lib/stores/session.svelte.ts';
	import { sidebar } from '#lib/stores/sidebar.svelte.ts';
	import { theme } from '#lib/stores/theme.svelte.ts';
	import { toasts } from '#lib/stores/toasts.svelte.ts';
	import Toasts from '#lib/components/organisms/Toasts.svelte';
	import UpdateBanner from '#lib/components/organisms/UpdateBanner.svelte';
	import type { UpdateStatus } from '#lib/api/types.ts';
	import { onMount } from 'svelte';

	let { children } = $props();

	// The update banner: a newer release (docs/updates.md). Best effort: a
	// server without the self-update simply shows none.
	let update = $state<UpdateStatus | null>(null);

	onMount(() => {
		clock.start();
		activity.start();
		live.connect();
		void projectNames.load(() => api.projects.list());
		api.update.status().then(
			(status) => (update = status),
			() => (update = null)
		);
		return () => {
			live.disconnect();
			activity.stop();
		};
	});

	// The API client forgets the session on 401: go to the login page.
	$effect(() => {
		if (!session.principal) {
			live.disconnect();
			void goto(loginUrl(page.url), { replaceState: true });
		}
	});

	// A closed stream may mean the session expired; checking it triggers the 401 hook.
	$effect(() => {
		if (live.status !== 'closed') return;
		api.auth.session().catch((e: unknown) => {
			if (e instanceof ApiError && e.status === 401) session.expire();
		});
	});

	async function logout() {
		try {
			await api.auth.logout();
		} catch {
			// Already signed out on the server: clear the local session anyway.
		}
		live.disconnect();
		session.clear();
	}
</script>

{#if session.principal}
	<AppShell
		groups={translateNavGroups(NAV_GROUPS)}
		pathname={page.url.pathname}
		version={update?.current_version ?? null}
		updateAvailable={update?.available ?? false}
		username={session.username}
		live={live.status}
		collapsed={sidebar.collapsed}
		onToggleCollapsed={() => sidebar.toggle()}
		theme={theme.mode}
		onToggleTheme={() => theme.cycle()}
		onLogout={logout}
	>
		{#if !page.url.pathname.startsWith('/settings/updates')}<UpdateBanner status={update} />{/if}
		{@render children()}
	</AppShell>
	<Toasts items={toasts.items} onDismiss={(id) => toasts.dismiss(id)} />
{/if}
