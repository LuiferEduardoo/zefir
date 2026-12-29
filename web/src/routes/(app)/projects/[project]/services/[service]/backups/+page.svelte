<script lang="ts">
	import { page } from '$app/state';
	import type { BackupDestination, BackupPolicy, BackupPolicyBody, MaskedSecret } from '#lib/api/types.ts';
	import { BackupHistory } from '#lib/backup-history.svelte.ts';
	import { draftFromPolicy, draftFromSuggestion, type PolicyDraft } from '#lib/backups.ts';
	import Button from '#lib/components/atoms/Button.svelte';
	import AsyncState from '#lib/components/molecules/AsyncState.svelte';
	import Notice from '#lib/components/molecules/Notice.svelte';
	import PageHeader from '#lib/components/molecules/PageHeader.svelte';
	import Section from '#lib/components/molecules/Section.svelte';
	import BackupPolicyForm from '#lib/components/organisms/BackupPolicyForm.svelte';
	import BackupPolicyList from '#lib/components/organisms/BackupPolicyList.svelte';
	import BackupTable from '#lib/components/organisms/BackupTable.svelte';
	import RestoreDialog from '#lib/components/organisms/RestoreDialog.svelte';
	import { t } from '#lib/i18n/i18n.svelte.ts';
	import { Action } from '#lib/stores/action.svelte.ts';
	import { poll } from '#lib/poll.ts';
	import { live } from '#lib/stores/live.svelte.ts';
	import { projectNames } from '#lib/stores/projects.svelte.ts';
	import { api, session } from '#lib/stores/session.svelte.ts';
	import { toasts } from '#lib/stores/toasts.svelte.ts';
	import { onMount, untrack } from 'svelte';

	const projectName = $derived(page.params.project ?? '');
	const serviceName = $derived(page.params.service ?? '');
	const base = $derived(`/projects/${encodeURIComponent(projectName)}/services/${encodeURIComponent(serviceName)}`);

	const history = new BackupHistory(
		api.backups,
		(message) => toasts.push(message),
		() => ({ project: projectName, service: serviceName })
	);

	let policies = $state<BackupPolicy[]>([]);
	let destinations = $state<BackupDestination[]>([]);
	let secrets = $state<MaskedSecret[]>([]);
	let loading = $state(true);
	let loadError = $state<unknown>(null);

	/** The policy form: `id` is null for a new one. */
	let form = $state<{ id: string | null; draft: PolicyDraft } | null>(null);
	const act = new Action();
	const save = new Action();

	const operator = $derived(session.can('deploy'));
	const admin = $derived(session.can('admin'));

	async function loadPolicies() {
		policies = await api.backups.policies(projectName, serviceName);
	}

	async function load() {
		loading = true;
		form = null;
		history.restoring = null;
		void history.load();
		try {
			[, destinations] = await Promise.all([loadPolicies(), api.backups.destinations()]);
			loadError = null;
		} catch (e) {
			loadError = e;
		} finally {
			loading = false;
		}
	}

	$effect(() => {
		void projectName;
		void serviceName;
		untrack(() => void load());
	});

	// Live events may be missed: ask while something is running.
	$effect(() => {
		if (history.active) return poll(() => history.load(), 3000);
	});

	onMount(() => live.subscribe((event) => history.onEvent(event)));

	async function openForm(policy?: BackupPolicy) {
		save.reset();
		// Names for the password field; typing one works without them.
		void Promise.all([api.secrets.listProject(projectName), api.secrets.listService(projectName, serviceName)])
			.then((lists) => (secrets = lists.flat()))
			.catch(() => {});
		if (policy) {
			form = { id: policy.id, draft: draftFromPolicy(policy) };
			return;
		}
		const suggestion = await act.run(() => api.backups.suggestion(projectName, serviceName));
		if (suggestion) form = { id: null, draft: draftFromSuggestion(suggestion) };
	}

	async function submitPolicy(body: BackupPolicyBody) {
		const id = form?.id;
		const saved = await save.run(() =>
			id ? api.backups.updatePolicy(id, body) : api.backups.createPolicy(projectName, serviceName, body)
		);
		if (!saved) return;
		form = null;
		toasts.push(t('backups.policySaved'));
		await loadPolicies().catch(() => {});
	}

	async function run(policy: BackupPolicy) {
		const started = await act.run(() => api.backups.run(policy.id));
		if (!started) return;
		toasts.push(t('backups.started'));
		await history.load();
	}

	async function removePolicy(policy: BackupPolicy) {
		const ok = await act.run(async () => {
			await api.backups.removePolicy(policy.id);
			return true;
		});
		if (!ok) return;
		policies = policies.filter((p) => p.id !== policy.id);
		toasts.push(t('backups.policyRemoved'));
	}
</script>

<PageHeader
	title={t('nav.backups')}
	subtitle={t('backups.serviceSubtitle', { service: `${projectNames.label(projectName)}/${serviceName}` })}
	breadcrumbs={[
		{ href: '/projects', label: t('nav.projects') },
		{ href: `/projects/${encodeURIComponent(projectName)}`, label: projectNames.label(projectName) },
		{ href: base, label: serviceName }
	]}
/>

<AsyncState {loading} error={loadError}>
	<Section title={form ? (form.id ? t('backups.editPolicy') : t('backups.addPolicy')) : t('backups.policies')}>
		{#snippet actions()}
			{#if admin && !form}<Button busy={act.busy} onclick={() => openForm()}>{t('backups.addPolicy')}</Button>{/if}
		{/snippet}
		{#if act.error}<Notice tone="danger">{act.error}</Notice>{/if}
		{#if form}
			<BackupPolicyForm
				bind:draft={form.draft}
				{destinations}
				secretKeys={[...new Set(secrets.map((s) => s.key))].sort()}
				suggested={!form.id}
				busy={save.busy}
				error={save.error}
				onSubmit={submitPolicy}
				onCancel={() => (form = null)}
			/>
		{:else}
			<BackupPolicyList
				{policies}
				{destinations}
				busy={act.busy}
				onRun={operator ? run : undefined}
				onEdit={admin ? openForm : undefined}
				onRemove={admin ? removePolicy : undefined}
			/>
		{/if}
		<p class="small muted note">{t('backups.onlyDatabase')} {t('backups.unencrypted')}</p>
		{#if !form && policies.length > 0 && policies.every((p) => p.destination === 'local')}
			<Notice tone="warning">{t('backups.localWarning')}</Notice>
		{/if}
	</Section>
</AsyncState>

<Section title={t('backups.history')}>
	<AsyncState loading={history.loading} error={history.error}>
		{#if history.remove.error}<Notice tone="danger">{history.remove.error}</Notice>{/if}
		<BackupTable
			backups={history.backups}
			busy={history.remove.busy}
			onRestore={admin ? (b) => history.open(b) : undefined}
			onDelete={admin ? (b) => history.delete(b) : undefined}
			onForget={admin ? (b) => history.forget(b) : undefined}
		/>
	</AsyncState>
</Section>

{#if history.restoring}
	<RestoreDialog
		backup={history.restoring}
		busy={history.restore.busy}
		error={history.restore.error}
		onRestore={(body) => history.startRestore(body)}
		onClose={() => (history.restoring = null)}
	/>
{/if}

<style>
	.note {
		margin: 0;
	}
</style>
