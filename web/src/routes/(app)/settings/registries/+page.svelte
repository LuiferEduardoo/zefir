<script lang="ts">
	import { t } from '#lib/i18n/i18n.svelte.ts';
	import type { RegistryCredential } from '#lib/api/types.ts';
	import AsyncState from '#lib/components/molecules/AsyncState.svelte';
	import Notice from '#lib/components/molecules/Notice.svelte';
	import PageHeader from '#lib/components/molecules/PageHeader.svelte';
	import Section from '#lib/components/molecules/Section.svelte';
	import RegistryForm from '#lib/components/organisms/RegistryForm.svelte';
	import RegistryList from '#lib/components/organisms/RegistryList.svelte';
	import { upsertCredential, type RegistryRequest } from '#lib/registry-form.ts';
	import { Action } from '#lib/stores/action.svelte.ts';
	import { api } from '#lib/stores/session.svelte.ts';
	import { toasts } from '#lib/stores/toasts.svelte.ts';
	import { onMount } from 'svelte';

	let credentials = $state<RegistryCredential[]>([]);
	let loading = $state(true);
	let loadError = $state<unknown>(null);
	const save = new Action();
	const remove = new Action();

	// The note around its inline code, in the current language.
	const note = $derived(t('shell.registriesNote').split('{scope}'));
	const hosts = $derived(credentials.map((c) => c.host));

	onMount(async () => {
		try {
			credentials = await api.registries.list();
		} catch (e) {
			loadError = e;
		} finally {
			loading = false;
		}
	});

	async function saveCredential(request: RegistryRequest): Promise<boolean> {
		const saved = await save.run(() => api.registries.set(request.host, request.body));
		if (!saved) return false;
		credentials = upsertCredential(credentials, saved);
		toasts.push(t('shell.registrySaved', { host: saved.host }));
		return true;
	}

	async function removeCredential(credential: RegistryCredential) {
		const ok = await remove.run(async () => {
			await api.registries.remove(credential.host);
			return true;
		});
		if (ok) {
			credentials = credentials.filter((c) => c.host !== credential.host);
			toasts.push(t('shell.registryRemoved', { host: credential.host }));
		}
	}
</script>

<PageHeader title={t('nav.registries')} subtitle={t('shell.registriesSubtitle')} />

<p class="small muted">{note[0]}<code>read:packages</code>{note[1] ?? ''}</p>

<AsyncState {loading} error={loadError}>
	{#if remove.error}<Notice tone="danger">{remove.error}</Notice>{/if}
	<RegistryList {credentials} busy={remove.busy} onRemove={removeCredential} />
</AsyncState>

<Section title={t('shell.registryFormTitle')}>
	<RegistryForm {hosts} busy={save.busy} error={save.error} onSubmit={saveCredential} />
</Section>
