<script lang="ts">
	import { page } from '$app/state';
	import { servicePath } from '#lib/api/endpoints.ts';
	import type { Deployment, DeploymentEvent } from '#lib/api/types.ts';
	import Badge from '#lib/components/atoms/Badge.svelte';
	import Time from '#lib/components/atoms/Time.svelte';
	import AsyncState from '#lib/components/molecules/AsyncState.svelte';
	import Notice from '#lib/components/molecules/Notice.svelte';
	import PageHeader from '#lib/components/molecules/PageHeader.svelte';
	import Section from '#lib/components/molecules/Section.svelte';
	import DeploymentTimeline from '#lib/components/organisms/DeploymentTimeline.svelte';
	import { deploymentDuration, isTerminal, statusTone } from '#lib/deployments.ts';
	import { formatDurationMs, humanize, shortId } from '#lib/format.ts';
	import { poll } from '#lib/poll.ts';
	import { clock } from '#lib/stores/clock.svelte.ts';
	import { api } from '#lib/stores/session.svelte.ts';

	const id = $derived(page.params.id ?? '');
	// The deployment response does not name its service; listings pass it in the URL.
	const serviceRef = $derived.by(() => {
		const project = page.url.searchParams.get('project');
		const name = page.url.searchParams.get('service');
		return project && name ? { project, name } : null;
	});

	let deployment = $state<Deployment | null>(null);
	let events = $state<DeploymentEvent[]>([]);
	let loading = $state(true);
	let loadError = $state<unknown>(null);

	async function refresh(deploymentId: string) {
		[deployment, events] = await Promise.all([api.deployments.get(deploymentId), api.deployments.events(deploymentId)]);
	}

	$effect(() => {
		const deploymentId = id;
		loading = true;
		let stop: (() => void) | null = null;
		refresh(deploymentId)
			.then(() => {
				loadError = null;
				if (deployment && !isTerminal(deployment.status))
					stop = poll(async () => {
						await refresh(deploymentId);
						return !(deployment && isTerminal(deployment.status));
					}, 1500);
			})
			.catch((e: unknown) => (loadError = e))
			.finally(() => (loading = false));
		return () => stop?.();
	});
</script>

<PageHeader title="Deployment {shortId(id)}" breadcrumbs={[{ href: '/deployments', label: 'Deployments' }]} />

<AsyncState {loading} error={loadError}>
	{#if deployment}
		<Section title="Summary">
			<dl class="summary">
				<div>
					<dt>Status</dt>
					<dd><Badge tone={statusTone(deployment.status)}>{humanize(deployment.status)}</Badge></dd>
				</div>
				{#if serviceRef}
					<div>
						<dt>Service</dt>
						<dd>
							<a href="/projects{servicePath(serviceRef.project, serviceRef.name)}">{serviceRef.project}/{serviceRef.name}</a>
						</dd>
					</div>
				{/if}
				<div>
					<dt>Trigger</dt>
					<dd>{deployment.trigger}</dd>
				</div>
				<div>
					<dt>Started</dt>
					<dd><Time at={deployment.started_at} absolute /></dd>
				</div>
				<div>
					<dt>Duration</dt>
					<dd>{formatDurationMs(deploymentDuration(deployment, clock.now))}</dd>
				</div>
				<div>
					<dt>Release</dt>
					<dd class="mono">{shortId(deployment.release_id)}</dd>
				</div>
				{#if deployment.image}
					<div class="wide">
						<dt>Image</dt>
						<dd class="mono small break">{deployment.image}</dd>
					</div>
				{/if}
			</dl>
			{#if deployment.error}<Notice tone="danger" title="Failed">{deployment.error}</Notice>{/if}
		</Section>
		<Section title="Progress">
			<DeploymentTimeline {events} />
		</Section>
	{/if}
</AsyncState>

<style>
	.summary {
		display: grid;
		grid-template-columns: repeat(auto-fit, minmax(min(100%, 170px), 1fr));
		gap: 0.75rem 1.25rem;
		margin: 0;
	}
	.wide {
		grid-column: 1 / -1;
	}
	dt {
		font-size: 0.78rem;
		font-weight: 600;
		text-transform: uppercase;
		color: var(--text-muted);
	}
	dd {
		margin: 0.15rem 0 0;
	}
</style>
