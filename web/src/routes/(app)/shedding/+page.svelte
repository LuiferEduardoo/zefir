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
	import { draftToPolicy, policyToDraft, type PolicyDraft } from '#lib/shedding-form.ts';
	import { Action } from '#lib/stores/action.svelte.ts';
	import { live } from '#lib/stores/live.svelte.ts';
	import { api } from '#lib/stores/session.svelte.ts';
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

	async function act(kind: 'pause' | 'resume' | 'releaseAll', message: string) {
		const next = await control.run(() => api.shedding[kind]());
		if (next) {
			status = next;
			toasts.push(message);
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
			toasts.push('Shedding policy saved.');
		}
	}

	async function resetPolicy() {
		const next = await save.run(() => api.shedding.resetPolicy());
		if (next) {
			applyPolicy(next);
			toasts.push('The configuration file policy applies again.');
		}
	}
</script>

<PageHeader
	title="Priority Shedding"
	subtitle="Stops lower-tier services under memory or CPU pressure and restores them when the node is calm."
/>

<AsyncState
	{loading}
	error={loadError}
	unavailable="Priority Shedding is unavailable: no agent (or no shedder) is attached to this Control Plane."
>
	{#if status}
		<Section title="Status">
			{#snippet actions()}
				{#if status?.paused}
					<Button busy={control.busy} onclick={() => act('resume', 'Shedding resumed.')}>Resume</Button>
				{:else}
					<Button busy={control.busy} onclick={() => act('pause', 'Shedding paused.')}>Pause</Button>
				{/if}
				<ConfirmButton
					variant="secondary"
					busy={control.busy}
					disabled={!status?.shed.length}
					question="Restore every shed service now?"
					confirmLabel="Release all"
					onConfirm={() => act('releaseAll', 'Every shed service is being restored.')}>Release all</ConfirmButton
				>
			{/snippet}
			{#if control.error}<Notice tone="danger">{control.error}</Notice>{/if}
			{#if status.paused}
				<Notice tone="warning">Paused: no automatic action until resumed. Shed services stay shed.</Notice>
			{/if}
			<SheddingStatusCard {status} />
		</Section>
	{/if}

	{#if draft && policy}
		<Section title="Policy">
			{#snippet actions()}
				<Badge tone={policy?.source === 'api' ? 'info' : 'neutral'}>
					{policy?.source === 'api' ? 'override set from the dashboard/API' : 'from the configuration file'}
				</Badge>
			{/snippet}
			<SheddingPolicyForm
				bind:draft
				{errors}
				source={policy.source}
				busy={save.busy}
				error={save.error}
				onSave={savePolicy}
				onReset={resetPolicy}
			/>
		</Section>
	{/if}
</AsyncState>
