<script lang="ts">
	import { projectNames } from '#lib/stores/projects.svelte.ts';
	import { page } from '$app/state';
	import { API_BASE } from '#lib/api/client.ts';
	import { streams } from '#lib/api/endpoints.ts';
	import Button from '#lib/components/atoms/Button.svelte';
	import Field from '#lib/components/molecules/Field.svelte';
	import PageHeader from '#lib/components/molecules/PageHeader.svelte';
	import LogViewer from '#lib/components/organisms/LogViewer.svelte';
	import { t, type MessageKey } from '#lib/i18n/i18n.svelte.ts';
	import { LogSession } from '#lib/logs.svelte.ts';
	import { api, session } from '#lib/stores/session.svelte.ts';
	import { onDestroy, untrack } from 'svelte';

	const projectName = $derived(page.params.project ?? '');
	const serviceName = $derived(page.params.service ?? '');

	const SINCE: { id: string; label: MessageKey; ms: number | null }[] = [
		{ id: '', label: 'workloads.anyTime', ms: null },
		{ id: '5m', label: 'workloads.last5Minutes', ms: 5 * 60_000 },
		{ id: '1h', label: 'workloads.lastHour', ms: 3_600_000 },
		{ id: '24h', label: 'workloads.last24Hours', ms: 86_400_000 }
	];

	let follow = $state(true);
	let tail = $state('200');
	let since = $state('');
	let filter = $state('');
	let streamFilter = $state<'all' | 'stdout' | 'stderr'>('all');
	let showTimestamps = $state(true);
	let autoscroll = $state(true);
	/** '' reads every node of the service, merged. */
	let node = $state('');
	/** The nodes the service is placed on. */
	let nodes = $state<string[]>([]);

	const logs = new LogSession({ onUnauthorized: () => session.expire() });

	const tailError = $derived(/^\d+$/.test(tail) && Number(tail) <= 10_000 ? null : t('workloads.tailRange'));

	function open() {
		if (tailError) return;
		const range = SINCE.find((s) => s.id === since);
		const url = streams.logs(API_BASE, projectName, serviceName, {
			follow,
			tail: Number(tail),
			since: range?.ms ? Date.now() - range.ms : undefined,
			node: node || undefined
		});
		logs.clear();
		void logs.start(url);
	}

	// (Re)open when the service changes, reading every node.
	$effect(() => {
		const project = projectName;
		const service = serviceName;
		untrack(() => {
			node = '';
			nodes = [];
			open();
		});
		api.services
			.get(project, service)
			.then((s) => {
				if (project === projectName && service === serviceName) nodes = (s.instances ?? []).map((i) => i.node);
			})
			.catch(() => {});
	});

	// Merged lines name their node; a single node's do not need to.
	const showNode = $derived(!node && (nodes.length > 1 || new Set(logs.lines.map((l) => l.node)).size > 1));

	onDestroy(() => logs.stop());

	const base = $derived(`/projects/${encodeURIComponent(projectName)}/services/${encodeURIComponent(serviceName)}`);
	const uid = $props.id();
</script>

<PageHeader
	title={t('workloads.logs')}
	subtitle={node
		? t('workloads.logsSubtitleNode', { service: `${projectNames.label(projectName)}/${serviceName}`, node })
		: t('workloads.logsSubtitle', { service: `${projectNames.label(projectName)}/${serviceName}` })}
	breadcrumbs={[
		{ href: '/projects', label: t('nav.projects') },
		{ href: `/projects/${encodeURIComponent(projectName)}`, label: projectNames.label(projectName) },
		{ href: base, label: serviceName }
	]}
/>

<form
	class="controls card"
	onsubmit={(e) => {
		e.preventDefault();
		open();
	}}
>
	<Field label={t('workloads.lastLines')} for="tail-{uid}" error={tailError}>
		<input id="tail-{uid}" inputmode="numeric" bind:value={tail} />
	</Field>
	<Field label={t('workloads.since')} for="since-{uid}">
		<select id="since-{uid}" bind:value={since}>
			{#each SINCE as option (option.id)}<option value={option.id}>{t(option.label)}</option>{/each}
		</select>
	</Field>
	{#if nodes.length > 1}
		<Field label={t('workloads.node')} for="node-{uid}">
			<select id="node-{uid}" bind:value={node}>
				<option value="">{t('workloads.allNodesMerged')}</option>
				{#each nodes as name (name)}<option value={name}>{name}</option>{/each}
			</select>
		</Field>
	{/if}
	<label class="check small"><input type="checkbox" bind:checked={follow} /> {t('workloads.followOutput')}</label>
	<div class="row">
		<Button type="submit" variant="primary">{logs.active ? t('workloads.restart') : t('workloads.open')}</Button>
		<Button disabled={!logs.active} onclick={() => logs.stop()}>{t('workloads.stop')}</Button>
		<Button variant="ghost" onclick={() => logs.clear()}>{t('workloads.clear')}</Button>
	</div>
</form>

<div class="filters">
	<input aria-label={t('workloads.filterLines')} placeholder={t('workloads.filterLinesPlaceholder')} bind:value={filter} />
	<select aria-label={t('workloads.stream')} bind:value={streamFilter}>
		<option value="all">stdout + stderr</option>
		<option value="stdout">stdout</option>
		<option value="stderr">stderr</option>
	</select>
	<label class="check small"><input type="checkbox" bind:checked={showTimestamps} /> {t('workloads.timestamps')}</label>
	<label class="check small"><input type="checkbox" bind:checked={autoscroll} /> {t('workloads.scrollToNewest')}</label>
</div>

<LogViewer
	lines={logs.lines}
	status={logs.status}
	end={logs.end}
	error={logs.error}
	dropped={logs.dropped}
	{autoscroll}
	{showTimestamps}
	{filter}
	{streamFilter}
	{showNode}
/>

<style>
	.controls {
		display: grid;
		grid-template-columns: repeat(auto-fit, minmax(min(100%, 160px), max-content));
		gap: 0.75rem 1rem;
		align-items: end;
	}
	.filters {
		display: flex;
		flex-wrap: wrap;
		gap: 0.5rem 1rem;
		align-items: center;
	}
	.filters input {
		flex: 1 1 14rem;
		width: auto;
	}
	.filters select {
		width: auto;
	}
	.check {
		display: inline-flex;
		align-items: center;
		gap: 0.35rem;
		white-space: nowrap;
	}
</style>
