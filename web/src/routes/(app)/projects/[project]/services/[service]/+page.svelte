<script lang="ts">
	import { projectNames } from '#lib/stores/projects.svelte.ts';
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import type {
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
	import ConnectionCard from '#lib/components/organisms/ConnectionCard.svelte';
	import DeploymentTable from '#lib/components/organisms/DeploymentTable.svelte';
	import ReleaseList from '#lib/components/organisms/ReleaseList.svelte';
	import SecretsPanel from '#lib/components/organisms/SecretsPanel.svelte';
	import ServiceForm from '#lib/components/organisms/ServiceForm.svelte';
	import ServiceSummary from '#lib/components/organisms/ServiceSummary.svelte';
	import { isTerminal, rolloutSummary, targetsBody } from '#lib/deployments.ts';
	import { t } from '#lib/i18n/i18n.svelte.ts';
	import { activeNodes } from '#lib/nodes.ts';
	import { poll } from '#lib/poll.ts';
	import { draftFromService, draftToBody, emptyDraft, formatVolume, type DraftErrors } from '#lib/service-form.ts';
	import { Action } from '#lib/stores/action.svelte.ts';
	import { live } from '#lib/stores/live.svelte.ts';
	import { api } from '#lib/stores/session.svelte.ts';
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

	const control = new Action();
	const deploy = new Action();
	const save = new Action();
	const secretAction = new Action();

	const running = $derived(deployments.some((d) => !isTerminal(d.status)));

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
		<Button busy={control.busy} onclick={() => lifecycle('start')}>{t('workloads.start')}</Button>
		<Button busy={control.busy} onclick={() => lifecycle('restart')}>{t('workloads.restart')}</Button>
		<ConfirmButton
			variant="secondary"
			busy={control.busy}
			question={t('workloads.stopQuestion', { name: serviceName })}
			confirmLabel={t('workloads.stop')}
			onConfirm={() => lifecycle('stop')}>{t('workloads.stop')}</ConfirmButton
		>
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
			</nav>
		</Section>

		{#if service.connection}
			<Section title={t('catalog.connection')}>
				<ConnectionCard connection={service.connection} />
			</Section>
		{/if}

		<Section title={t('workloads.deploy')}>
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
			<ReleaseList {releases} busy={deploy.busy} onRollback={(r) => rollback(r)} />
		</Section>

		<Section title={t('workloads.configuration')}>
			{#snippet actions()}
				{#if !editing}<Button onclick={startEditing}>{t('common.edit')}</Button>{/if}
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
				onSet={setSecret}
				onDelete={deleteSecret}
			/>
		</Section>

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
