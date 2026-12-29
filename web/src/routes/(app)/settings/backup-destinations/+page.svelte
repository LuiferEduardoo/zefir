<script lang="ts">
	import type { BackupDestination, BackupDestinationBody } from '#lib/api/types.ts';
	import AsyncState from '#lib/components/molecules/AsyncState.svelte';
	import Notice from '#lib/components/molecules/Notice.svelte';
	import PageHeader from '#lib/components/molecules/PageHeader.svelte';
	import Section from '#lib/components/molecules/Section.svelte';
	import BackupDestinationForm from '#lib/components/organisms/BackupDestinationForm.svelte';
	import BackupDestinationList from '#lib/components/organisms/BackupDestinationList.svelte';
	import { t } from '#lib/i18n/i18n.svelte.ts';
	import { Action } from '#lib/stores/action.svelte.ts';
	import { api } from '#lib/stores/session.svelte.ts';
	import { toasts } from '#lib/stores/toasts.svelte.ts';
	import { onMount } from 'svelte';

	let destinations = $state<BackupDestination[]>([]);
	let editing = $state<BackupDestination | undefined>();
	let loading = $state(true);
	let loadError = $state<unknown>(null);
	const save = new Action();
	const remove = new Action();

	onMount(async () => {
		try {
			destinations = await api.backups.destinations();
		} catch (e) {
			loadError = e;
		} finally {
			loading = false;
		}
	});

	function edit(destination?: BackupDestination) {
		save.reset();
		editing = destination;
	}

	async function submit(body: BackupDestinationBody): Promise<boolean> {
		const id = editing?.id;
		const saved = await save.run(() =>
			id ? api.backups.updateDestination(id, body) : api.backups.createDestination(body)
		);
		if (!saved) return false;
		destinations = [...destinations.filter((d) => d.id !== saved.id), saved].sort((a, b) => a.name.localeCompare(b.name));
		toasts.push(t('backups.destinationSaved', { name: saved.name }));
		editing = undefined;
		return true;
	}

	async function removeDestination(destination: BackupDestination) {
		const ok = await remove.run(async () => {
			await api.backups.removeDestination(destination.id);
			return true;
		});
		if (!ok) return;
		destinations = destinations.filter((d) => d.id !== destination.id);
		if (editing?.id === destination.id) edit();
		toasts.push(t('backups.destinationRemoved', { name: destination.name }));
	}
</script>

<PageHeader title={t('nav.backupDestinations')} subtitle={t('backups.destinationsSubtitle')} />

<AsyncState {loading} error={loadError}>
	{#if remove.error}<Notice tone="danger">{remove.error}</Notice>{/if}
	<BackupDestinationList {destinations} busy={remove.busy} onEdit={edit} onRemove={removeDestination} />
</AsyncState>

<Section title={editing ? t('backups.editDestination', { name: editing.name }) : t('backups.addDestination')}>
	{#key editing?.id}
		<BackupDestinationForm
			saved={editing}
			busy={save.busy}
			error={save.error}
			onSubmit={submit}
			onCancel={editing ? () => edit() : undefined}
		/>
	{/key}
	<p class="small muted">{t('backups.unencrypted')}</p>
</Section>
