<script lang="ts">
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
		toasts.push(`Credential for ${saved.host} saved.`);
		return true;
	}

	async function removeCredential(credential: RegistryCredential) {
		const ok = await remove.run(async () => {
			await api.registries.remove(credential.host);
			return true;
		});
		if (ok) {
			credentials = credentials.filter((c) => c.host !== credential.host);
			toasts.push(`Credential for ${credential.host} removed.`);
		}
	}
</script>

<PageHeader title="Registries" subtitle="Credentials the agents use to pull private images, for every project." />

<p class="small muted">
	The token needs read access to packages (for ghcr.io, a classic PAT with <code>read:packages</code>); changes apply
	at the next deployment.
</p>

<AsyncState {loading} error={loadError}>
	{#if remove.error}<Notice tone="danger">{remove.error}</Notice>{/if}
	<RegistryList {credentials} busy={remove.busy} onRemove={removeCredential} />
</AsyncState>

<Section title="Add or replace a credential">
	<RegistryForm {hosts} busy={save.busy} error={save.error} onSubmit={saveCredential} />
</Section>
