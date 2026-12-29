<script lang="ts">
	import { projectNames } from '#lib/stores/projects.svelte.ts';
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import type {
		Build,
		Deployment,
		DeploymentAccepted,
		DeploymentTargets,
		MaskedSecret,
		NodeInfo,
		Release,
		Service,
		ServiceHealth
	} from '#lib/api/types.ts';
	import Button from '#lib/components/atoms/Button.svelte';
	import AsyncState from '#lib/components/molecules/AsyncState.svelte';
	import ConfirmButton from '#lib/components/molecules/ConfirmButton.svelte';
	import Notice from '#lib/components/molecules/Notice.svelte';
	import PageHeader from '#lib/components/molecules/PageHeader.svelte';
	import SecretOnce from '#lib/components/molecules/SecretOnce.svelte';
	import TargetsPicker from '#lib/components/molecules/TargetsPicker.svelte';
	import Section from '#lib/components/molecules/Section.svelte';
	import BuildTable from '#lib/components/organisms/BuildTable.svelte';
	import ConnectionCard from '#lib/components/organisms/ConnectionCard.svelte';
	import GitSourceSummary from '#lib/components/organisms/GitSourceSummary.svelte';
	import DeploymentTable from '#lib/components/organisms/DeploymentTable.svelte';
	import ReleaseList from '#lib/components/organisms/ReleaseList.svelte';
	import SecretsPanel from '#lib/components/organisms/SecretsPanel.svelte';
	import ServiceForm from '#lib/components/organisms/ServiceForm.svelte';
	import ServiceSummary from '#lib/components/organisms/ServiceSummary.svelte';
	import { anyBuildRunning } from '#lib/builds.ts';
	import { isTerminal, rolloutSummary, targetsBody } from '#lib/deployments.ts';
	import { GithubPicker } from '#lib/github-picker.svelte.ts';
	import { t } from '#lib/i18n/i18n.svelte.ts';
	import { activeNodes } from '#lib/nodes.ts';
	import { poll } from '#lib/poll.ts';
	import { draftFromService, draftToBody, emptyDraft, formatVolume, type DraftErrors } from '#lib/service-form.ts';
	import { Action } from '#lib/stores/action.svelte.ts';
	import { live } from '#lib/stores/live.svelte.ts';
	import { api, session } from '#lib/stores/session.svelte.ts';
	import { toasts } from '#lib/stores/toasts.svelte.ts';
	import { onMount } from 'svelte';

	const projectName = $derived(page.params.project ?? '');
	const serviceName = $derived(page.params.service ?? '');

	let service = $state<Service | null>(null);
	let health = $state<ServiceHealth | null>(null);
	let deployments = $state<Deployment[]>([]);
	let releases = $state<Release[]>([]);
	let secrets = $state<MaskedSecret[]>([]);
	let loading = $state(true);
	let loadError = $state<unknown>(null);

	let image = $state('');
	let editing = $state(false);
	let draft = $state(emptyDraft());
	let errors = $state<DraftErrors>({});
	let webhookSecret = $state<string | null>(null);
	let targetNodes = $state<string[]>([]);
	let targetTags = $state('');
	let targetsError = $state<string | null>(null);
	/** Registered nodes, suggested by the placement field. */
	let fleet = $state<NodeInfo[]>([]);
	/** Builds of a service built from GitHub, newest first. */
	let builds = $state<Build[]>([]);
	/** The source pickers of the edit form, when GitHub sources are available. */
	const github = new GithubPicker(api.github);

	const control = new Action();
	const deploy = new Action();
	const save = new Action();
	const secretAction = new Action();
	const build = new Action();

	/** Deploys, builds, rollbacks and start/stop/restart. */
	const operator = $derived(session.can('deploy'));
	/** Configuration, secrets, the webhook and deletion. */
	const admin = $derived(session.can('admin'));
	const running = $derived(deployments.some((d) => !isTerminal(d.status)));
	const gitSource = $derived(service?.source?.type === 'github' ? service.source : null);
	const building = $derived(anyBuildRunning(builds));

	async function refreshBuilds() {
		builds = service?.source?.type === 'github' ? await api.builds.listForService(projectName, serviceName, 20) : [];
	}

	async function refreshDeployments() {
		[deployments, releases] = await Promise.all([
			api.deployments.listForService(projectName, serviceName, 10),
			api.deployments.releases(projectName, serviceName)
		]);
	}

	async function refreshService() {
		service = await api.services.get(projectName, serviceName);
		health = await api.services.health(projectName, serviceName).catch(() => null);
	}

	async function load() {
		loading = true;
		try {
			await Promise.all([
				refreshService(),
				refreshDeployments(),
				api.secrets.listService(projectName, serviceName).then((s) => (secrets = s))
			]);
			image = service?.image ?? '';
			await refreshBuilds().catch(() => {});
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
		editing = false;
		webhookSecret = null;
		targetNodes = [];
		targetTags = '';
		targetsError = null;
		void load();
	});

	// Follow a running deployment until it finishes.
	$effect(() => {
		if (!running) return;
		return poll(async () => {
			await refreshDeployments();
			if (!deployments.some((d) => !isTerminal(d.status))) {
				await refreshService();
				return false;
			}
		}, 2000);
	});

	// Follow a running build, then the deployment it starts.
	$effect(() => {
		if (!building) return;
		return poll(async () => {
			await refreshBuilds();
			if (!anyBuildRunning(builds)) {
				await Promise.all([refreshService(), refreshDeployments()]);
				return false;
			}
		}, 2000);
	});

	/** Builds the branch's head (or `commit`) and deploys it. */
	async function triggerBuild(commit?: string) {
		const queued = await build.run(() =>
			api.builds.create(projectName, serviceName, commit ? { commit } : {})
		);
		if (!queued) return;
		toasts.push(t('git.buildQueued'));
		builds = [queued, ...builds.filter((b) => b.id !== queued.id)];
	}

	onMount(() =>
		live.subscribe((event) => {
			const id = service?.id;
			if (!id) return;
			if (
				(event.type === 'health_changed' || event.type === 'crash_loop' || event.type === 'crash_loop_recovered') &&
				event.data.service.id === id
			)
				void refreshService().catch(() => {});
			if (event.type === 'shedding' && event.data.services.some((s) => s.id === id))
				void refreshService().catch(() => {});
		})
	);

	const base = $derived(`/projects/${encodeURIComponent(projectName)}/services/${encodeURIComponent(serviceName)}`);

	async function lifecycle(verb: 'start' | 'stop' | 'restart') {
		const ok = await control.run(async () => {
			await api.services[verb](projectName, serviceName);
			return true;
		});
		if (ok) {
			toasts.push(t(`workloads.${verb}Requested`, { name: serviceName }));
			await refreshService().catch(() => {});
		}
	}

	/** The chosen deploy targets; `null` when they are invalid. */
	function chosenTargets(): { targets: DeploymentTargets | undefined } | null {
		const { targets, error } = targetsBody(targetNodes, targetTags);
		targetsError = error;
		return error ? null : { targets };
	}

	async function queued(kind: 'deployment' | 'rollback', accepted: DeploymentAccepted) {
		const refs = accepted.rollout?.deployments ?? [];
		const failed = refs.filter((d) => d.status === 'failed');
		const targets = rolloutSummary(refs.map((d) => d.node));
		const message =
			kind === 'deployment'
				? t('workloads.deploymentQueued', { targets })
				: t('workloads.rollbackQueued', { targets });
		const nodes = failed.map((d) => `${d.node ?? '?'} (${d.error ?? t('workloads.failed')})`).join(', ');
		toasts.push(failed.length ? `${message} ${t('workloads.failedAtOnce', { nodes })}` : message);
		await refreshDeployments().catch(() => {});
	}

	async function triggerDeploy(event: SubmitEvent) {
		event.preventDefault();
		const target = image.trim();
		const chosen = chosenTargets();
		if (!target || !chosen) return;
		const accepted = await deploy.run(() => api.deployments.create(projectName, serviceName, target, chosen.targets));
		if (accepted) await queued('deployment', accepted);
	}

	async function rollback(release?: Release) {
		const chosen = chosenTargets();
		if (!chosen) return;
		const accepted = await deploy.run(() =>
			api.deployments.rollback(projectName, serviceName, release?.id, chosen.targets)
		);
		if (accepted) await queued('rollback', accepted);
	}

	function startEditing() {
		if (!service) return;
		draft = draftFromService(service);
		errors = {};
		save.reset();
		editing = true;
		void api.nodes
			.list()
			.then((nodes) => (fleet = activeNodes(nodes)))
			.catch(() => {});
		const source = draft.source;
		void github.load().then((available) => {
			if (available) github.prefill(source);
		});
	}

	async function saveService() {
		const result = draftToBody(draft, 'update');
		errors = result.errors;
		if (!result.body) return;
		const body = result.body;
		const updated = await save.run(() => api.services.update(projectName, serviceName, body));
		if (updated) {
			service = updated;
			editing = false;
			await refreshBuilds().catch(() => {});
			toasts.push(t('workloads.serviceSaved'));
		}
	}

	async function deleteService() {
		const ok = await control.run(async () => {
			await api.services.remove(projectName, serviceName);
			return true;
		});
		if (ok) {
			toasts.push(t('workloads.serviceDeleted', { name: serviceName }));
			await goto(`/projects/${encodeURIComponent(projectName)}`);
		}
	}

	async function rotateWebhookSecret() {
		const result = await control.run(() => api.services.rotateWebhookSecret(projectName, serviceName));
		if (result) webhookSecret = result.secret;
	}

	async function setSecret(key: string, value: string): Promise<boolean> {
		const saved = await secretAction.run(() => api.secrets.setService(projectName, serviceName, key, value));
		if (!saved) return false;
		secrets = [...secrets.filter((s) => s.key !== key), saved].sort((a, b) => a.key.localeCompare(b.key));
		toasts.push(t('workloads.serviceSecretSaved', { key }));
		return true;
	}

	/** The configured probe for people: "http /health on port 8080, every 5000 ms". */
	function probeSummary(probe: NonNullable<Service['probe']>): string {
		let text = probe.path ? `${probe.kind} ${probe.path}` : probe.kind;
		if (probe.port) text = t('workloads.probeOnPort', { probe: text, port: probe.port });
		return t('workloads.probeEvery', { probe: text, interval: probe.interval_ms ?? '' });
	}

	async function deleteSecret(key: string) {
		const ok = await secretAction.run(async () => {
			await api.secrets.removeService(projectName, serviceName, key);
			return true;
		});
		if (ok) secrets = secrets.filter((s) => s.key !== key);
	}
</script>

<PageHeader
	title={serviceName}
	breadcrumbs={[
		{ href: '/projects', label: t('nav.projects') },
		{ href: `/projects/${encodeURIComponent(projectName)}`, label: projectNames.label(projectName) }
	]}
>
	{#snippet actions()}
		{#if operator}
			<Button busy={control.busy} onclick={() => lifecycle('start')}>{t('workloads.start')}</Button>
			<Button busy={control.busy} onclick={() => lifecycle('restart')}>{t('workloads.restart')}</Button>
			<ConfirmButton
				variant="secondary"
				busy={control.busy}
				question={t('workloads.stopQuestion', { name: serviceName })}
				confirmLabel={t('workloads.stop')}
				onConfirm={() => lifecycle('stop')}>{t('workloads.stop')}</ConfirmButton
			>
		{/if}
	{/snippet}
</PageHeader>
{#if control.error}<Notice tone="danger">{control.error}</Notice>{/if}

<AsyncState {loading} error={loadError}>
	{#if service}
		<Section title={t('workloads.status')}>
			<ServiceSummary {service} {health} />
			<nav class="row" aria-label={t('workloads.serviceViews')}>
				<a href="{base}/logs">{t('workloads.logs')}</a>
				<span aria-hidden="true">·</span>
				<a href="{base}/metrics">{t('workloads.metrics')}</a>
				<span aria-hidden="true">·</span>
				<a href="{base}/backups">{t('nav.backups')}</a>
			</nav>
		</Section>

		{#if service.connection}
			<Section title={t('catalog.connection')}>
				<ConnectionCard connection={service.connection} />
			</Section>
		{/if}

		{#if gitSource}
			<Section title={t('git.buildsTitle')}>
				{#snippet actions()}
					{#if operator}
						<Button variant="primary" busy={build.busy} disabled={building} onclick={() => triggerBuild()}
							>{t('git.deployLatest')}</Button
						>
					{/if}
				{/snippet}
				<GitSourceSummary source={gitSource} lastBuild={builds[0] ?? service.last_build ?? null} />
				{#if building}<Notice>{t('git.buildRunning')}</Notice>{/if}
				{#if build.error}<Notice tone="danger">{build.error}</Notice>{/if}
				<BuildTable
					{builds}
					repository={gitSource.repository}
					service={{ project: projectName, name: serviceName }}
					busy={build.busy}
					onRedeploy={operator ? (b) => triggerBuild(b.commit.sha) : undefined}
				/>
			</Section>
		{/if}

		<Section title={operator ? t('workloads.deploy') : t('nav.deployments')}>
			{#if operator}
				<form class="deploy" onsubmit={triggerDeploy}>
					<label class="sr-only" for="deploy-image">{t('workloads.image')}</label>
					<input id="deploy-image" class="mono" spellcheck="false" bind:value={image} placeholder={service.image} />
					<Button type="submit" variant="primary" busy={deploy.busy} disabled={running || !image.trim()}>{t('workloads.deploy')}</Button>
					<ConfirmButton
						variant="secondary"
						busy={deploy.busy}
						disabled={running || releases.length < 2}
						question={t('workloads.rollBackPreviousQuestion')}
						confirmLabel={t('workloads.rollBack')}
						onConfirm={() => rollback()}>{t('workloads.rollBack')}</ConfirmButton
					>
				</form>
				{#if (service.instances?.length ?? 0) > 1}
					<TargetsPicker
						nodes={service.instances?.map((i) => i.node) ?? []}
						bind:selected={targetNodes}
						bind:tags={targetTags}
						error={targetsError}
					/>
				{/if}
			{/if}
			{#if running}<Notice>{t('workloads.deploymentInProgress')}</Notice>{/if}
			{#if service.shed}
				<Notice tone="warning">
					{t('workloads.shedNotice')}
				</Notice>
			{/if}
			{#if deploy.error}<Notice tone="danger">{deploy.error}</Notice>{/if}
			<DeploymentTable {deployments} service={{ project: projectName, name: serviceName }} />
		</Section>

		<Section title={t('workloads.releases')}>
			<ReleaseList {releases} busy={deploy.busy} onRollback={operator ? (r) => rollback(r) : undefined} />
		</Section>

		<Section title={t('workloads.configuration')}>
			{#snippet actions()}
				{#if admin && !editing}<Button onclick={startEditing}>{t('common.edit')}</Button>{/if}
			{/snippet}
			{#if editing}
				<ServiceForm
					bind:draft
					mode="update"
					{errors}
					busy={save.busy}
					error={save.error}
					onSubmit={saveService}
					onCancel={() => (editing = false)}
					nodeNames={fleet.map((n) => n.name)}
					nodeTags={[...new Set(fleet.flatMap((n) => n.tags))].sort()}
					github={github.available ? github : undefined}
				/>
			{:else}
				<dl class="config small">
					<dt>{t('workloads.environment')}</dt>
					<dd class="mono break">{service.env.join(', ') || '—'}</dd>
					<dt>{t('workloads.secretReferences')}</dt>
					<dd class="mono break">{service.secrets.join(', ') || '—'}</dd>
					<dt>{t('workloads.probe')}</dt>
					<dd>
						{#if service.probe}
							{probeSummary(service.probe)}
						{:else}
							{t('workloads.probeDefault')}
						{/if}
					</dd>
					<dt>{t('workloads.stopGrace')}</dt>
					<dd>{service.stop_grace_secs} s</dd>
					<dt>{t('workloads.migration')}</dt>
					<dd class="mono break">{service.migrate_cmd?.join(' ') ?? '—'}</dd>
					<dt>{t('workloads.volumes')}</dt>
					<dd class="mono break">{(service.volumes ?? []).map(formatVolume).join(', ') || '—'}</dd>
				</dl>
			{/if}
		</Section>

		<Section title={t('workloads.serviceSecrets')}>
			<SecretsPanel
				{secrets}
				scope="service"
				busy={secretAction.busy}
				error={secretAction.error}
				onSet={admin ? setSecret : undefined}
				onDelete={admin ? deleteSecret : undefined}
			/>
		</Section>

		{#if admin}
			<Section title={t('workloads.deployWebhook')}>
				<p class="small muted">
					{t('workloads.webhookHintBefore')} <code>/api/v1/hooks/deploy/{projectName}/{serviceName}</code>.
					{t('workloads.webhookHintAfter')}
				</p>
				{#if webhookSecret}
					<SecretOnce label={t('workloads.webhookSigningSecret')} value={webhookSecret} onDone={() => (webhookSecret = null)} />
				{:else}
					<div>
						<ConfirmButton
							variant="secondary"
							busy={control.busy}
							question={t('workloads.rotateWebhookQuestion')}
							confirmLabel={t('workloads.rotate')}
							onConfirm={rotateWebhookSecret}>{t('workloads.rotateWebhookSecret')}</ConfirmButton
						>
					</div>
				{/if}
			</Section>

			<Section title={t('workloads.dangerZone')}>
				<div>
					<ConfirmButton
						busy={control.busy}
						question={t('workloads.deleteServiceQuestion', { name: serviceName })}
						confirmLabel={t('workloads.deleteService')}
						onConfirm={deleteService}>{t('workloads.deleteService')}</ConfirmButton
					>
				</div>
			</Section>
		{/if}
	{/if}
</AsyncState>

<style>
	.deploy {
		display: flex;
		flex-wrap: wrap;
		gap: 0.5rem;
	}
	.deploy input {
		flex: 1 1 18rem;
		width: auto;
	}
	.config {
		display: grid;
		grid-template-columns: max-content minmax(0, 1fr);
		gap: 0.35rem 1rem;
		margin: 0;
	}
	.config dt {
		font-weight: 600;
		color: var(--text-muted);
	}
	.config dd {
		margin: 0;
	}
</style>
