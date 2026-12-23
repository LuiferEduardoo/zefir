<script lang="ts">
	import { projectNames } from '#lib/stores/projects.svelte.ts';
	import { page } from '$app/state';
	import { API_BASE } from '#lib/api/client.ts';
	import { streams } from '#lib/api/endpoints.ts';
	import Button from '#lib/components/atoms/Button.svelte';
	import Field from '#lib/components/molecules/Field.svelte';
	import PageHeader from '#lib/components/molecules/PageHeader.svelte';
	import LogViewer from '#lib/components/organisms/LogViewer.svelte';
	import { LogSession } from '#lib/logs.svelte.ts';
	import { api, session } from '#lib/stores/session.svelte.ts';
	import { onDestroy, untrack } from 'svelte';

	const projectName = $derived(page.params.project ?? '');
	const serviceName = $derived(page.params.service ?? '');

	const SINCE: { id: string; label: string; ms: number | null }[] = [
		{ id: '', label: 'Any time', ms: null },
		{ id: '5m', label: 'Last 5 minutes', ms: 5 * 60_000 },
		{ id: '1h', label: 'Last hour', ms: 3_600_000 },
		{ id: '24h', label: 'Last 24 hours', ms: 86_400_000 }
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

	const tailError = $derived(/^\d+$/.test(tail) && Number(tail) <= 10_000 ? null : 'Use 0-10000.');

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
	title="Logs"
	subtitle="Output of the live containers of {projectNames.label(projectName)}/{serviceName}{node ? ` on ${node}` : ''}."
	breadcrumbs={[
		{ href: '/projects', label: 'Projects' },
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
	<Field label="Last lines" for="tail-{uid}" error={tailError}>
		<input id="tail-{uid}" inputmode="numeric" bind:value={tail} />
	</Field>
	<Field label="Since" for="since-{uid}">
		<select id="since-{uid}" bind:value={since}>
			{#each SINCE as option (option.id)}<option value={option.id}>{option.label}</option>{/each}
		</select>
	</Field>
	{#if nodes.length > 1}
		<Field label="Node" for="node-{uid}">
			<select id="node-{uid}" bind:value={node}>
				<option value="">All nodes (merged)</option>
				{#each nodes as name (name)}<option value={name}>{name}</option>{/each}
			</select>
		</Field>
	{/if}
	<label class="check small"><input type="checkbox" bind:checked={follow} /> Follow new output</label>
	<div class="row">
		<Button type="submit" variant="primary">{logs.active ? 'Restart' : 'Open'}</Button>
		<Button disabled={!logs.active} onclick={() => logs.stop()}>Stop</Button>
		<Button variant="ghost" onclick={() => logs.clear()}>Clear</Button>
	</div>
</form>

<div class="filters">
	<input aria-label="Filter lines" placeholder="Filter lines…" bind:value={filter} />
	<select aria-label="Stream" bind:value={streamFilter}>
		<option value="all">stdout + stderr</option>
		<option value="stdout">stdout</option>
		<option value="stderr">stderr</option>
	</select>
	<label class="check small"><input type="checkbox" bind:checked={showTimestamps} /> Timestamps</label>
	<label class="check small"><input type="checkbox" bind:checked={autoscroll} /> Scroll to newest</label>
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
