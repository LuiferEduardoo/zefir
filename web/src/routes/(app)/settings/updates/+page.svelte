<script lang="ts">
	import type { UpdateSettings, UpdateStatus } from '#lib/api/types.ts';
	import AsyncState from '#lib/components/molecules/AsyncState.svelte';
	import Notice from '#lib/components/molecules/Notice.svelte';
	import PageHeader from '#lib/components/molecules/PageHeader.svelte';
	import Section from '#lib/components/molecules/Section.svelte';
	import AgentUpdateTable from '#lib/components/organisms/AgentUpdateTable.svelte';
	import UpdateSettingsForm from '#lib/components/organisms/UpdateSettingsForm.svelte';
	import UpdateSummary from '#lib/components/organisms/UpdateSummary.svelte';
	import { t } from '#lib/i18n/i18n.svelte.ts';
	import { Action } from '#lib/stores/action.svelte.ts';
	import { api, session } from '#lib/stores/session.svelte.ts';
	import { toasts } from '#lib/stores/toasts.svelte.ts';
	import { onMount } from 'svelte';

	let status = $state<UpdateStatus | null>(null);
	let loading = $state(true);
	let loadError = $state<unknown>(null);
	const check = new Action();
	const apply = new Action();
	const save = new Action();

	const admin = $derived(session.principal?.scopes.includes('admin') ?? false);

	async function load() {
		try {
			status = await api.update.status();
			loadError = null;
		} catch (e) {
			loadError = e;
		} finally {
			loading = false;
		}
	}

	onMount(() => {
		void load();
		// While an update or a rollout runs, follow it.
		const timer = setInterval(() => {
			if (status?.request || status?.agents_updating) void load();
		}, 5000);
		return () => clearInterval(timer);
	});

	async function checkNow() {
		const next = await check.run(() => api.update.check());
		if (next) {
			status = next;
			toasts.push(t('updates.checked.toast'));
		}
	}

	async function applyNow() {
		const next = await apply.run(() => api.update.apply());
		if (!next) return;
		status = next;
		toasts.push(
			next.request ? t('updates.requested', { version: next.request.version }) : t('updates.agentsStarted')
		);
	}

	async function saveSettings(settings: UpdateSettings) {
		const saved = await save.run(() => api.update.setSettings(settings));
		if (!saved) return;
		toasts.push(t('updates.saved'));
		await load();
	}
</script>

<PageHeader title={t('nav.updates')} subtitle={t('updates.subtitle')} />

<AsyncState {loading} error={loadError}>
	{#if status}
		{#if check.error}<Notice tone="danger">{check.error}</Notice>{/if}
		{#if apply.error}<Notice tone="danger">{apply.error}</Notice>{/if}
		<UpdateSummary
			{status}
			{admin}
			checking={check.busy}
			applying={apply.busy}
			onCheck={checkNow}
			onApply={applyNow}
		/>
		<Section title={t('updates.agents')}>
			<AgentUpdateTable agents={status.agents} />
		</Section>
		<Section title={t('updates.settings')}>
			{#key status.settings}
				<UpdateSettingsForm
					settings={status.settings}
					busy={save.busy}
					error={save.error}
					disabled={!admin}
					onSubmit={saveSettings}
				/>
			{/key}
		</Section>
	{/if}
</AsyncState>
