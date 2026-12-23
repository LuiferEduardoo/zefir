<script lang="ts">
	import { page } from '$app/state';
	import type { GithubApp, GithubOverview } from '#lib/api/types.ts';
	import Button from '#lib/components/atoms/Button.svelte';
	import AsyncState from '#lib/components/molecules/AsyncState.svelte';
	import CopyValue from '#lib/components/molecules/CopyValue.svelte';
	import Notice from '#lib/components/molecules/Notice.svelte';
	import PageHeader from '#lib/components/molecules/PageHeader.svelte';
	import Section from '#lib/components/molecules/Section.svelte';
	import TextField from '#lib/components/molecules/TextField.svelte';
	import GitSourcesList from '#lib/components/organisms/GitSourcesList.svelte';
	import { parseGithubNotice, submitManifest } from '#lib/github.ts';
	import { t } from '#lib/i18n/i18n.svelte.ts';
	import { Action } from '#lib/stores/action.svelte.ts';
	import { api } from '#lib/stores/session.svelte.ts';
	import { toasts } from '#lib/stores/toasts.svelte.ts';
	import { onMount } from 'svelte';

	let overview = $state<GithubOverview | null>(null);
	let loading = $state(true);
	let loadError = $state<unknown>(null);
	let organization = $state('');
	const connect = new Action();
	const manage = new Action();

	// Set by GitHub's redirect back (`?github=…`); follows the language.
	const notice = $derived(parseGithubNotice(page.url.searchParams));

	async function load() {
		try {
			overview = await api.github.overview();
			loadError = null;
		} catch (e) {
			loadError = e;
		} finally {
			loading = false;
		}
	}

	onMount(load);

	function replaceApp(app: GithubApp) {
		if (overview) overview.apps = overview.apps.map((a) => (a.id === app.id ? app : a));
	}

	async function connectGithub(event: SubmitEvent) {
		event.preventDefault();
		const manifest = await connect.run(() => api.github.manifest(organization.trim() || undefined));
		// Leaves the dashboard for GitHub, which sends the browser back here.
		if (manifest) submitManifest(manifest);
	}

	async function install(app: GithubApp) {
		const result = await manage.run(() => api.github.install(app.id));
		if (result) window.location.assign(result.url);
	}

	async function sync(app: GithubApp) {
		const synced = await manage.run(() => api.github.sync(app.id));
		if (synced) {
			replaceApp(synced);
			toasts.push(t('git.synced', { name: synced.name }));
		}
	}

	async function remove(app: GithubApp) {
		const result = await manage.run(() => api.github.remove(app.id));
		if (!result) return;
		if (overview) overview.apps = overview.apps.filter((a) => a.id !== app.id);
		const removed = t('git.removed', { name: app.name });
		toasts.push(result.note ? `${removed} ${result.note}` : removed);
	}
</script>

<PageHeader title={t('nav.gitSources')} subtitle={t('git.subtitle')} />

{#if notice}<Notice tone={notice.tone}>{notice.message}</Notice>{/if}

<AsyncState {loading} error={loadError}>
	{#if overview}
		{#if !overview.enabled}
			<Notice tone="info">{t('git.disabled')}</Notice>
		{:else}
			{#if !overview.builds}<Notice tone="warning">{t('git.noBuilds')}</Notice>{/if}
			<Notice tone="warning">{t('git.trustWarning')}</Notice>

			<Section title={t('git.connect')}>
				{#if overview.public_url === null}
					<Notice tone="info">{t('git.publicUrlMissing')}</Notice>
				{:else}
					<p class="small muted">{t('git.connectHint')}</p>
					<form class="stack connect" onsubmit={connectGithub}>
						<TextField
							label={t('git.organization')}
							spellcheck={false}
							autocomplete="off"
							placeholder="acme"
							hint={t('git.organizationHint')}
							bind:value={organization}
						/>
						<div><Button type="submit" variant="primary" busy={connect.busy}>{t('git.connect')}</Button></div>
					</form>
					{#if connect.error}<Notice tone="danger">{connect.error}</Notice>{/if}
				{/if}
				{#if overview.webhook_url}
					<div class="stack webhook">
						<span class="small"><strong>{t('git.webhookUrl')}</strong></span>
						<CopyValue value={overview.webhook_url} label={t('git.webhookUrl')} />
						<span class="small muted">{t('git.webhookUrlHint')}</span>
					</div>
				{/if}
			</Section>

			<Section title={t('git.appsTitle')}>
				{#if manage.error}<Notice tone="danger">{manage.error}</Notice>{/if}
				<GitSourcesList apps={overview.apps} busy={manage.busy} onInstall={install} onSync={sync} onRemove={remove} />
			</Section>
		{/if}
	{/if}
</AsyncState>

<style>
	.connect {
		max-width: 28rem;
		gap: 0.6rem;
	}
	.webhook {
		gap: 0.3rem;
	}
</style>
