<script lang="ts">
	import { page } from '$app/state';
	import { API_BASE } from '#lib/api/client.ts';
	import { servicePath, streams } from '#lib/api/endpoints.ts';
	import type { Build, Rollout } from '#lib/api/types.ts';
	import Badge from '#lib/components/atoms/Badge.svelte';
	import Time from '#lib/components/atoms/Time.svelte';
	import AsyncState from '#lib/components/molecules/AsyncState.svelte';
	import Notice from '#lib/components/molecules/Notice.svelte';
	import PageHeader from '#lib/components/molecules/PageHeader.svelte';
	import Section from '#lib/components/molecules/Section.svelte';
	import ServiceRefLink from '#lib/components/molecules/ServiceRefLink.svelte';
	import BuildLogView from '#lib/components/organisms/BuildLogView.svelte';
	import { BuildLog } from '#lib/build-log.svelte.ts';
	import { buildDuration, buildTone, commitSubject, isBuildTerminal } from '#lib/builds.ts';
	import { statusTone } from '#lib/deployments.ts';
	import { poll } from '#lib/poll.ts';
	import { formatDurationMs, humanize, shortId } from '#lib/format.ts';
	import { t, tv } from '#lib/i18n/i18n.svelte.ts';
	import { clock } from '#lib/stores/clock.svelte.ts';
	import { api, session } from '#lib/stores/session.svelte.ts';

	const id = $derived(page.params.id ?? '');
	let build = $state<Build | null>(null);
	let rollout = $state<Rollout | null>(null);
	let loading = $state(true);
	let loadError = $state<unknown>(null);

	async function refresh(buildId: string) {
		build = await api.builds.get(buildId);
		// The rollout is a bonus: a failure leaves the build shown alone.
		rollout = build.rollout_id ? await api.deployments.rollout(build.rollout_id).catch(() => null) : null;
	}

	const log = new BuildLog({
		onUnauthorized: () => session.expire(),
		// The stream ends with the build: read its final state once.
		onEnd: () => void refresh(id).catch(() => {})
	});

	$effect(() => {
		const buildId = id;
		loading = true;
		refresh(buildId)
			.then(() => (loadError = null))
			.catch((e: unknown) => (loadError = e))
			.finally(() => (loading = false));
		void log.start(streams.buildLogs(API_BASE, buildId));
		return () => log.stop();
	});

	// Follow the build's status, then the rollout it starts.
	const settled = $derived(!!build && isBuildTerminal(build.status) && rollout?.status !== 'running');
	$effect(() => {
		if (loading || loadError || settled) return;
		const buildId = id;
		return poll(async () => {
			await refresh(buildId);
			return !(build && isBuildTerminal(build.status) && rollout?.status !== 'running');
		}, 2000);
	});

	// Listings pass the service in the URL; the rollout names it too.
	const serviceRef = $derived.by(() => {
		const project = page.url.searchParams.get('project');
		const name = page.url.searchParams.get('service');
		if (project && name) return { project, name };
		return rollout ? { project: rollout.service.project, name: rollout.service.name } : null;
	});

	function deploymentHref(deploymentId: string): string {
		if (!serviceRef) return `/deployments/${encodeURIComponent(deploymentId)}`;
		const query = new URLSearchParams({ project: serviceRef.project, service: serviceRef.name });
		return `/deployments/${encodeURIComponent(deploymentId)}?${query.toString()}`;
	}

	const breadcrumbs = $derived(
		serviceRef
			? [
					{ href: '/projects', label: t('nav.projects') },
					{ href: `/projects/${encodeURIComponent(serviceRef.project)}`, label: serviceRef.project },
					{ href: servicePath(serviceRef.project, serviceRef.name), label: serviceRef.name }
				]
			: [{ href: '/deployments', label: t('nav.deployments') }]
	);
	const duration = $derived(build ? buildDuration(build, clock.now) : null);
</script>

<PageHeader title={t('git.buildTitle', { id: shortId(id) })} {breadcrumbs} />

<AsyncState {loading} error={loadError}>
	{#if build}
		<Section title={t('workloads.summary')}>
			<dl class="summary">
				<div>
					<dt>{t('workloads.status')}</dt>
					<dd><Badge tone={buildTone(build.status)}>{tv('buildStatus', build.status, humanize)}</Badge></dd>
				</div>
				{#if serviceRef}
					<div>
						<dt>{t('workloads.service')}</dt>
						<dd><ServiceRefLink project={serviceRef.project} name={serviceRef.name} /></dd>
					</div>
				{/if}
				<div>
					<dt>{t('git.branch')}</dt>
					<dd class="mono">{build.branch}</dd>
				</div>
				<div>
					<dt>{t('workloads.trigger')}</dt>
					<dd>{tv('trigger', build.trigger)}</dd>
				</div>
				<div>
					<dt>{t('git.colCreated')}</dt>
					<dd><Time at={build.created_at} absolute /></dd>
				</div>
				<div>
					<dt>{t('workloads.duration')}</dt>
					<dd>{duration === null ? '—' : formatDurationMs(duration)}</dd>
				</div>
				<div class="wide">
					<dt>{t('git.commit')}</dt>
					<dd>
						<span class="mono">{build.commit.short_sha}</span>
						{commitSubject(build.commit.message)}
						{#if build.commit.author}<span class="muted">{t('git.by', { author: build.commit.author })}</span>{/if}
					</dd>
				</div>
				{#if build.image}
					<div class="wide">
						<dt>{t('workloads.image')}</dt>
						<dd class="mono small break">{build.image}</dd>
					</div>
				{/if}
				{#if build.image_id}
					<div class="wide">
						<dt>{t('git.imageId')}</dt>
						<dd class="mono small break">{build.image_id}</dd>
					</div>
				{/if}
			</dl>
			{#if build.error}
				<Notice
					tone={build.status === 'failed' ? 'danger' : 'warning'}
					title={build.status === 'succeeded' ? t('git.notDeployedTitle') : t('workloads.failedTitle')}>{build.error}</Notice
				>
			{/if}
		</Section>

		<Section title={t('git.deployment')}>
			{#if !build.deploy}
				<p class="small muted">{t('git.buildOnly')}</p>
			{:else if rollout && rollout.deployments.length}
				<ul class="deployments">
					{#each rollout.deployments as deployment (deployment.id)}
						<li>
							<a href={deploymentHref(deployment.id)}
								>{deployment.node ? t('git.deploymentOn', { node: deployment.node }) : t('git.viewDeployment')}</a
							>
							<Badge tone={statusTone(deployment.status)}
								>{tv('status', deployment.status, humanize)}</Badge
							>
						</li>
					{/each}
				</ul>
			{:else}
				<p class="small muted">—</p>
			{/if}
		</Section>
	{/if}
</AsyncState>

<Section title={t('git.log')}>
	<BuildLogView lines={log.lines} status={log.status} error={log.error} />
</Section>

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
	.deployments {
		list-style: none;
		margin: 0;
		padding: 0;
		display: flex;
		flex-direction: column;
		gap: 0.35rem;
	}
	.deployments li {
		display: flex;
		gap: 0.5rem;
		align-items: center;
		flex-wrap: wrap;
	}
</style>
