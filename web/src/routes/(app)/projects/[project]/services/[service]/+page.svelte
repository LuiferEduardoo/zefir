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
	import DeploymentTable from '#lib/components/organisms/DeploymentTable.svelte';
	import ReleaseList from '#lib/components/organisms/ReleaseList.svelte';
	import SecretsPanel from '#lib/components/organisms/SecretsPanel.svelte';
	import ServiceForm from '#lib/components/organisms/ServiceForm.svelte';
	import ServiceSummary from '#lib/components/organisms/ServiceSummary.svelte';
	import { isTerminal, rolloutSummary, targetsBody } from '#lib/deployments.ts';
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
			toasts.push(`${serviceName}: ${verb} requested.`);
			await refreshService().catch(() => {});
		}
	}

	/** The chosen deploy targets; `null` when they are invalid. */
	function chosenTargets(): { targets: DeploymentTargets | undefined } | null {
		const { targets, error } = targetsBody(targetNodes, targetTags);
		targetsError = error;
		return error ? null : { targets };
	}

	async function queued(kind: string, accepted: DeploymentAccepted) {
		const refs = accepted.rollout?.deployments ?? [];
		const failed = refs.filter((d) => d.status === 'failed');
		toasts.push(
			`${kind} queued${rolloutSummary(refs.map((d) => d.node))}.${failed.length ? ` Failed at once on ${failed.map((d) => `${d.node ?? '?'} (${d.error ?? 'failed'})`).join(', ')}.` : ''}`
		);
		await refreshDeployments().catch(() => {});
	}

	async function triggerDeploy(event: SubmitEvent) {
		event.preventDefault();
		const target = image.trim();
		const chosen = chosenTargets();
		if (!target || !chosen) return;
		const accepted = await deploy.run(() => api.deployments.create(projectName, serviceName, target, chosen.targets));
		if (accepted) await queued('Deployment', accepted);
	}

	async function rollback(release?: Release) {
		const chosen = chosenTargets();
		if (!chosen) return;
		const accepted = await deploy.run(() =>
			api.deployments.rollback(projectName, serviceName, release?.id, chosen.targets)
		);
		if (accepted) await queued('Rollback', accepted);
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
			toasts.push('Service saved. Changes apply at the next deployment.');
		}
	}

	async function deleteService() {
		const ok = await control.run(async () => {
			await api.services.remove(projectName, serviceName);
			return true;
		});
		if (ok) {
			toasts.push(`Service ${serviceName} deleted.`);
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
		toasts.push(`Secret ${key} saved. It applies at the next deployment.`);
		return true;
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
		{ href: '/projects', label: 'Projects' },
		{ href: `/projects/${encodeURIComponent(projectName)}`, label: projectNames.label(projectName) }
	]}
>
	{#snippet actions()}
		<Button busy={control.busy} onclick={() => lifecycle('start')}>Start</Button>
		<Button busy={control.busy} onclick={() => lifecycle('restart')}>Restart</Button>
		<ConfirmButton
			variant="secondary"
			busy={control.busy}
			question="Stop {serviceName}? Its domains will answer 503."
			confirmLabel="Stop"
			onConfirm={() => lifecycle('stop')}>Stop</ConfirmButton
		>
	{/snippet}
</PageHeader>
{#if control.error}<Notice tone="danger">{control.error}</Notice>{/if}

<AsyncState {loading} error={loadError}>
	{#if service}
		<Section title="Status">
			<ServiceSummary {service} {health} />
			<nav class="row" aria-label="Service views">
				<a href="{base}/logs">Logs</a>
				<span aria-hidden="true">·</span>
				<a href="{base}/metrics">Metrics</a>
			</nav>
		</Section>

		<Section title="Deploy">
			<form class="deploy" onsubmit={triggerDeploy}>
				<label class="sr-only" for="deploy-image">Image</label>
				<input id="deploy-image" class="mono" spellcheck="false" bind:value={image} placeholder={service.image} />
				<Button type="submit" variant="primary" busy={deploy.busy} disabled={running || !image.trim()}>Deploy</Button>
				<ConfirmButton
					variant="secondary"
					busy={deploy.busy}
					disabled={running || releases.length < 2}
					question="Roll back to the previous release?"
					confirmLabel="Roll back"
					onConfirm={() => rollback()}>Roll back</ConfirmButton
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
			{#if running}<Notice>A deployment is in progress; this page follows it.</Notice>{/if}
			{#if service.shed}
				<Notice tone="warning">
					This service is shed: deploying is refused until it is started (it is then pinned) or shedding releases
					every service.
				</Notice>
			{/if}
			{#if deploy.error}<Notice tone="danger">{deploy.error}</Notice>{/if}
			<DeploymentTable {deployments} service={{ project: projectName, name: serviceName }} />
		</Section>

		<Section title="Releases">
			<ReleaseList {releases} busy={deploy.busy} onRollback={(r) => rollback(r)} />
		</Section>

		<Section title="Configuration">
			{#snippet actions()}
				{#if !editing}<Button onclick={startEditing}>Edit</Button>{/if}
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
					<dt>Environment</dt>
					<dd class="mono break">{service.env.join(', ') || '—'}</dd>
					<dt>Secret references</dt>
					<dd class="mono break">{service.secrets.join(', ') || '—'}</dd>
					<dt>Probe</dt>
					<dd>
						{#if service.probe}
							{service.probe.kind}{service.probe.path ? ` ${service.probe.path}` : ''}{service.probe.port
								? ` on port ${service.probe.port}`
								: ''}, every {service.probe.interval_ms} ms
						{:else}
							TCP on the public port (default)
						{/if}
					</dd>
					<dt>Stop grace</dt>
					<dd>{service.stop_grace_secs} s</dd>
					<dt>Migration</dt>
					<dd class="mono break">{service.migrate_cmd?.join(' ') ?? '—'}</dd>
					<dt>Volumes</dt>
					<dd class="mono break">{(service.volumes ?? []).map(formatVolume).join(', ') || '—'}</dd>
				</dl>
			{/if}
		</Section>

		<Section title="Service secrets">
			<SecretsPanel
				{secrets}
				scope="service"
				busy={secretAction.busy}
				error={secretAction.error}
				onSet={setSecret}
				onDelete={deleteSecret}
			/>
		</Section>

		<Section title="Deploy webhook">
			<p class="small muted">
				CI can deploy with a signed request to <code>/api/v1/hooks/deploy/{projectName}/{serviceName}</code>.
				Rotating creates a new signing secret and invalidates the previous one.
			</p>
			{#if webhookSecret}
				<SecretOnce label="Webhook signing secret" value={webhookSecret} onDone={() => (webhookSecret = null)} />
			{:else}
				<div>
					<ConfirmButton
						variant="secondary"
						busy={control.busy}
						question="Rotate the webhook secret? CI using the old one stops working."
						confirmLabel="Rotate"
						onConfirm={rotateWebhookSecret}>Rotate webhook secret</ConfirmButton
					>
				</div>
			{/if}
		</Section>

		<Section title="Danger zone">
			<div>
				<ConfirmButton
					busy={control.busy}
					question="Delete {serviceName}, its containers and its route?"
					confirmLabel="Delete service"
					onConfirm={deleteService}>Delete service</ConfirmButton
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
