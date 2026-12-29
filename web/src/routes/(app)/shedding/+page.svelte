<script lang="ts">
	import type { SheddingPolicyResponse, SheddingStatus } from '#lib/api/types.ts';
	import Badge from '#lib/components/atoms/Badge.svelte';
	import Button from '#lib/components/atoms/Button.svelte';
	import AsyncState from '#lib/components/molecules/AsyncState.svelte';
	import ConfirmButton from '#lib/components/molecules/ConfirmButton.svelte';
	import Notice from '#lib/components/molecules/Notice.svelte';
	import PageHeader from '#lib/components/molecules/PageHeader.svelte';
	import Section from '#lib/components/molecules/Section.svelte';
	import SheddingPolicyForm from '#lib/components/organisms/SheddingPolicyForm.svelte';
	import SheddingStatusCard from '#lib/components/organisms/SheddingStatusCard.svelte';
	import { t } from '#lib/i18n/i18n.svelte.ts';
	import { draftToPolicy, policyToDraft, type PolicyDraft } from '#lib/shedding-form.ts';
	import { Action } from '#lib/stores/action.svelte.ts';
	import { live } from '#lib/stores/live.svelte.ts';
	import { api, session } from '#lib/stores/session.svelte.ts';
	import { toasts } from '#lib/stores/toasts.svelte.ts';
	import { onMount } from 'svelte';

	let status = $state<SheddingStatus | null>(null);
	let policy = $state<SheddingPolicyResponse | null>(null);
	let draft = $state<PolicyDraft | null>(null);
	let errors = $state<Record<string, string>>({});
	let loading = $state(true);
	let loadError = $state<unknown>(null);

	const control = new Action();
	const save = new Action();
	const admin = $derived(session.can('admin'));

	async function load() {
		try {
			[status, policy] = await Promise.all([api.shedding.status(), api.shedding.policy()]);
			draft = policyToDraft(policy.policy);
			loadError = null;
		} catch (e) {
			loadError = e;
		} finally {
			loading = false;
		}
	}

	onMount(() => {
		void load();
		return live.subscribe((event) => {
			if (event.type === 'shedding')
				void api.shedding
					.status()
					.then((s) => (status = s))
					.catch(() => {});
		});
	});

	const ACTION_TOASTS = {
		pause: 'ops.shedding.pausedToast',
		resume: 'ops.shedding.resumed',
		releaseAll: 'ops.shedding.releasing'
	} as const;

	async function act(kind: 'pause' | 'resume' | 'releaseAll') {
		const next = await control.run(() => api.shedding[kind]());
		if (next) {
			status = next;
			toasts.push(t(ACTION_TOASTS[kind]));
		}
	}

	function applyPolicy(next: SheddingPolicyResponse) {
		policy = next;
		draft = policyToDraft(next.policy);
		errors = {};
		if (status) status = { ...status, enabled: next.policy.enabled, policy_source: next.source };
	}

	async function savePolicy() {
		if (!draft) return;
		const result = draftToPolicy(draft);
		errors = result.errors;
		if (!result.policy) return;
		const body = result.policy;
		const next = await save.run(() => api.shedding.setPolicy(body));
		if (next) {
			applyPolicy(next);
			toasts.push(t('ops.shedding.policySaved'));
		}
	}

	async function resetPolicy() {
		const next = await save.run(() => api.shedding.resetPolicy());
		if (next) {
			applyPolicy(next);
			toasts.push(t('ops.shedding.policyReset'));
		}
	}
</script>

<PageHeader title={t('ops.shedding.title')} subtitle={t('ops.shedding.subtitle')} />

<AsyncState
	{loading}
	error={loadError}
	unavailable={t('ops.shedding.unavailable')}
>
	{#if status}
		<Section title={t('ops.status')}>
			{#snippet actions()}
				{#if admin}
					{#if status?.paused}
						<Button busy={control.busy} onclick={() => act('resume')}>{t('ops.shedding.resume')}</Button>
					{:else}
						<Button busy={control.busy} onclick={() => act('pause')}>{t('ops.shedding.pause')}</Button>
					{/if}
					<ConfirmButton
						variant="secondary"
						busy={control.busy}
						disabled={!status?.shed.length}
						question={t('ops.shedding.releaseQuestion')}
						confirmLabel={t('ops.shedding.releaseAll')}
						onConfirm={() => act('releaseAll')}>{t('ops.shedding.releaseAll')}</ConfirmButton
					>
				{/if}
			{/snippet}
			{#if control.error}<Notice tone="danger">{control.error}</Notice>{/if}
			{#if status.paused}
				<Notice tone="warning">{t('ops.shedding.pausedNotice')}</Notice>
			{/if}
			<SheddingStatusCard {status} />
		</Section>
	{/if}

	{#if draft && policy}
		<Section title={t('ops.shedding.policy')}>
			{#snippet actions()}
				<Badge tone={policy?.source === 'api' ? 'info' : 'neutral'}>
					{policy?.source === 'api' ? t('ops.shedding.sourceApi') : t('ops.shedding.sourceConfig')}
				</Badge>
			{/snippet}
			<SheddingPolicyForm
				bind:draft
				{errors}
				source={policy.source}
				readonly={!admin}
				busy={save.busy}
				error={save.error}
				onSave={savePolicy}
				onReset={resetPolicy}
			/>
		</Section>
	{/if}
</AsyncState>
