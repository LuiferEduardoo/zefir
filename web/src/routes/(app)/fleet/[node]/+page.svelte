<script lang="ts">
	import ServiceRefLink from '#lib/components/molecules/ServiceRefLink.svelte';
	import { page } from '$app/state';
	import type { NodeDetail, ServiceHealth } from '#lib/api/types.ts';
	import Badge from '#lib/components/atoms/Badge.svelte';
	import Button from '#lib/components/atoms/Button.svelte';
	import AsyncState from '#lib/components/molecules/AsyncState.svelte';
	import ConfirmButton from '#lib/components/molecules/ConfirmButton.svelte';
	import Notice from '#lib/components/molecules/Notice.svelte';
	import PageHeader from '#lib/components/molecules/PageHeader.svelte';
	import Section from '#lib/components/molecules/Section.svelte';
	import TextField from '#lib/components/molecules/TextField.svelte';
	import HealthTable from '#lib/components/organisms/HealthTable.svelte';
	import MetricsGrid from '#lib/components/organisms/MetricsGrid.svelte';
	import NodeSummary from '#lib/components/organisms/NodeSummary.svelte';
	import { t } from '#lib/i18n/i18n.svelte.ts';
	import { hostCharts } from '#lib/metric-charts.ts';
	import { MetricsLoader } from '#lib/metrics-loader.svelte.ts';
	import { applyLiveness, parseSlugList } from '#lib/nodes.ts';
	import { Action } from '#lib/stores/action.svelte.ts';
	import { clock } from '#lib/stores/clock.svelte.ts';
	import { live } from '#lib/stores/live.svelte.ts';
	import { api, session } from '#lib/stores/session.svelte.ts';
	import { toasts } from '#lib/stores/toasts.svelte.ts';
	import { onMount, untrack } from 'svelte';

	const name = $derived(page.params.node ?? '');

	let node = $state<NodeDetail | null>(null);
	let loading = $state(true);
	let loadError = $state<unknown>(null);
	let health = $state<ServiceHealth[]>([]);
	let healthError = $state<unknown>(null);

	let editingTags = $state(false);
	let tagsText = $state('');
	let tagsError = $state<string | null>(null);
	const tagAction = new Action();
	const revokeAction = new Action();
	const admin = $derived(session.can('admin'));

	const loader = new MetricsLoader((query) => api.nodes.metrics(name, query));
	const charts = $derived(hostCharts(loader.series));
	const revoked = $derived(node?.status === 'revoked');

	async function loadHealth(nodeName: string) {
		try {
			health = await api.nodes.health(nodeName);
			healthError = null;
		} catch (e) {
			healthError = e;
		}
	}

	async function load(nodeName: string) {
		loading = true;
		try {
			node = await api.nodes.get(nodeName);
			loadError = null;
			if (node.status !== 'revoked') {
				void loadHealth(nodeName);
				void loader.load();
			}
		} catch (e) {
			loadError = e;
		} finally {
			loading = false;
		}
	}

	$effect(() => {
		const nodeName = name;
		editingTags = false;
		untrack(() => void load(nodeName));
	});

	onMount(() =>
		live.subscribe((event) => {
			if (!node) return;
			if (event.type === 'node_liveness' && event.data.node === node.name) {
				const [next] = applyLiveness([node], event.data);
				node = { ...node, heartbeat: next.heartbeat };
			} else if (event.type === 'metrics' && event.data.node === node.name && event.data.host) {
				loader.push(event.data.at, event.data.host);
			} else if (
				(event.type === 'health_changed' || event.type === 'crash_loop' || event.type === 'crash_loop_recovered') &&
				event.data.node === node.name
			) {
				void loadHealth(node.name);
			}
		})
	);

	function startEditingTags() {
		tagsText = node?.tags.join(', ') ?? '';
		tagsError = null;
		tagAction.reset();
		editingTags = true;
	}

	async function saveTags(event: SubmitEvent) {
		event.preventDefault();
		if (!node) return;
		const { values, error } = parseSlugList(tagsText);
		tagsError = error;
		if (error) return;
		const current = node;
		const updated = await tagAction.run(() => api.nodes.setTags(current.name, values));
		if (updated) {
			node = { ...current, ...updated };
			editingTags = false;
			toasts.push(t('ops.node.tagsSaved', { name: current.name }));
		}
	}

	async function revoke() {
		if (!node) return;
		const current = node;
		const updated = await revokeAction.run(() => api.nodes.revoke(current.name));
		if (updated) {
			// A revoked node runs nothing: reload to drop its services.
			toasts.push(t('ops.node.revoked', { name: current.name }));
			await load(current.name);
		}
	}
</script>

<PageHeader title={name} breadcrumbs={[{ href: '/fleet', label: t('nav.fleet') }]}>
	{#snippet actions()}
		{#if admin && node && !node.local && !revoked}
			<ConfirmButton
				busy={revokeAction.busy}
				question={t('ops.node.revokeQuestion', { name })}
				confirmLabel={t('ops.node.revokeNode')}
				onConfirm={revoke}>{t('ops.node.revoke')}</ConfirmButton
			>
		{/if}
	{/snippet}
</PageHeader>
{#if revokeAction.error}<Notice tone="danger">{revokeAction.error}</Notice>{/if}

<AsyncState {loading} error={loadError}>
	{#if node}
		{#if revoked}
			<Notice tone="warning" title={t('ops.node.revokedTitle')}>{t('ops.node.revokedNotice')}</Notice>
		{/if}
		<Section title={t('ops.node')}>
			<NodeSummary {node} now={clock.now} />
		</Section>

		<Section title={t('ops.tags')}>
			{#snippet actions()}
				{#if admin && !editingTags && !revoked}<Button onclick={startEditingTags}>{t('common.edit')}</Button>{/if}
			{/snippet}
			{#if editingTags}
				<form class="stack" onsubmit={saveTags} novalidate>
					<TextField
						label={t('ops.tags')}
						spellcheck={false}
						placeholder="prod, arm64"
						hint={t('ops.node.tagsHint')}
						error={tagsError}
						bind:value={tagsText}
					/>
					{#if tagAction.error}<Notice tone="danger">{tagAction.error}</Notice>{/if}
					<div class="row">
						<Button type="submit" variant="primary" busy={tagAction.busy}>{t('ops.node.saveTags')}</Button>
						<Button variant="ghost" onclick={() => (editingTags = false)}>{t('common.cancel')}</Button>
					</div>
				</form>
			{:else}
				<p class="row">
					{#each node.tags as tag (tag)}<Badge>{tag}</Badge>{:else}<span class="muted small">{t('ops.node.noTags')}</span>{/each}
				</p>
			{/if}
		</Section>

		<Section title={t('ops.node.services', { count: node.services.length })}>
			{#if node.services.length}
				<ul class="services">
					{#each node.services as s (s.id)}
						<li><ServiceRefLink project={s.project} name={s.name} /></li>
					{/each}
				</ul>
			{:else}
				<p class="muted small">{t('ops.node.noServices')}</p>
			{/if}
		</Section>

		{#if !revoked}
			<Section title={t('ops.serviceHealth')}>
				<AsyncState loading={false} error={healthError} unavailable={t('ops.node.unavailable')}>
					<HealthTable {health} />
				</AsyncState>
			</Section>

			<Section title={t('ops.node.hostMetrics')}>
				<AsyncState
					loading={loader.loading && !loader.series}
					error={loader.error}
					unavailable={t('ops.node.unavailable')}
				>
					<MetricsGrid
						{charts}
						series={loader.series}
						query={loader.query}
						range={loader.range}
						live={loader.live}
						onRange={(range) => loader.load(range)}
					/>
				</AsyncState>
			</Section>
		{/if}
	{/if}
</AsyncState>

<style>
	.services {
		margin: 0;
		padding-left: 1.1rem;
		display: flex;
		flex-direction: column;
		gap: 0.25rem;
	}
</style>
