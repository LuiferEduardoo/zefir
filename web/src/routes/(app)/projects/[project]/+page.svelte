<script lang="ts">
	import { page } from '$app/state';
	import { goto } from '$app/navigation';
	import { servicePath } from '#lib/api/endpoints.ts';
	import type { MaskedSecret, Project, Service } from '#lib/api/types.ts';
	import Badge from '#lib/components/atoms/Badge.svelte';
	import Button from '#lib/components/atoms/Button.svelte';
	import AsyncState from '#lib/components/molecules/AsyncState.svelte';
	import ConfirmButton from '#lib/components/molecules/ConfirmButton.svelte';
	import Notice from '#lib/components/molecules/Notice.svelte';
	import PageHeader from '#lib/components/molecules/PageHeader.svelte';
	import Section from '#lib/components/molecules/Section.svelte';
	import DisplayNameForm from '#lib/components/organisms/DisplayNameForm.svelte';
	import SecretsPanel from '#lib/components/organisms/SecretsPanel.svelte';
	import ServiceForm from '#lib/components/organisms/ServiceForm.svelte';
	import ServicePathChooser from '#lib/components/organisms/ServicePathChooser.svelte';
	import { GithubPicker } from '#lib/github-picker.svelte.ts';
	import { draftToBody, emptyDraft, type DraftErrors, type SourceKind } from '#lib/service-form.ts';
	import { t, tv } from '#lib/i18n/i18n.svelte.ts';
	import { Action } from '#lib/stores/action.svelte.ts';
	import { projectNames } from '#lib/stores/projects.svelte.ts';
	import { api, session } from '#lib/stores/session.svelte.ts';
	import { toasts } from '#lib/stores/toasts.svelte.ts';
	import { onMount } from 'svelte';

	const name = $derived(page.params.project ?? '');

	let project = $state<Project | null>(null);
	let services = $state<Service[]>([]);
	let secrets = $state<MaskedSecret[]>([]);
	let loading = $state(true);
	let loadError = $state<unknown>(null);

	/** Picking how to add a service: from an image, a database or the catalog. */
	let choosing = $state(false);
	let creating = $state(false);
	let draft = $state(emptyDraft());
	let errors = $state<DraftErrors>({});
	const create = new Action();
	const secretAction = new Action();
	const remove = new Action();
	const rename = new Action();
	let renaming = $state(false);
	/** Everything this page changes needs an administrator. */
	const admin = $derived(session.can('admin'));
	/** GitHub sources, when the server has them (only an administrator may ask). */
	const github = new GithubPicker(api.github);
	onMount(() => {
		if (admin) void github.load();
	});

	function startCreating(kind: SourceKind) {
		choosing = false;
		creating = true;
		draft = emptyDraft(kind);
		errors = {};
	}

	async function load(projectName: string) {
		loading = true;
		try {
			[project, services, secrets] = await Promise.all([
				api.projects.get(projectName),
				api.services.list(projectName),
				api.secrets.listProject(projectName)
			]);
			projectNames.remember(project);
			loadError = null;
		} catch (e) {
			loadError = e;
		} finally {
			loading = false;
		}
	}

	$effect(() => {
		void load(name);
	});

	async function createService() {
		const result = draftToBody(draft, 'create');
		errors = result.errors;
		if (!result.body) return;
		const body = result.body;
		const service = await create.run(() => api.services.create(name, body));
		if (service) {
			toasts.push(t('workloads.serviceCreated', { name: service.name }));
			await goto(servicePath(name, service.name));
		}
	}

	async function setSecret(key: string, value: string): Promise<boolean> {
		const saved = await secretAction.run(() => api.secrets.setProject(name, key, value));
		if (!saved) return false;
		secrets = [...secrets.filter((s) => s.key !== key), saved].sort((a, b) => a.key.localeCompare(b.key));
		toasts.push(t('workloads.secretSaved', { key }));
		return true;
	}

	async function deleteSecret(key: string) {
		const ok = await secretAction.run(async () => {
			await api.secrets.removeProject(name, key);
			return true;
		});
		if (ok) secrets = secrets.filter((s) => s.key !== key);
	}

	async function saveDisplayName(displayName: string | null) {
		const saved = await rename.run(() => api.projects.rename(name, displayName));
		if (!saved) return;
		project = saved;
		projectNames.remember(saved);
		renaming = false;
		toasts.push(
			saved.display_name
				? t('workloads.projectRenamed', { name, displayName: saved.display_name })
				: t('workloads.displayNameRemoved', { name })
		);
	}

	async function deleteProject() {
		const ok = await remove.run(async () => {
			await api.projects.remove(name);
			return true;
		});
		if (ok) {
			toasts.push(t('workloads.projectDeleted', { name }));
			await goto('/projects');
		}
	}

	const stateTone = (s: Service) => (s.shed ? 'warning' : s.desired_state === 'running' ? 'success' : 'neutral');
</script>

<PageHeader
	title={project?.display_name || name}
	titleNote={project?.display_name ? name : undefined}
	breadcrumbs={[{ href: '/projects', label: t('nav.projects') }]}
>
	{#snippet actions()}
		{#if admin}
			{#if project && !renaming}<Button onclick={() => (renaming = true)}>{t('workloads.rename')}</Button>{/if}
			<ConfirmButton
				question={t('workloads.deleteProjectQuestion', { name })}
				confirmLabel={t('workloads.deleteProject')}
				busy={remove.busy}
				onConfirm={deleteProject}>{t('workloads.deleteProject')}</ConfirmButton
			>
		{/if}
	{/snippet}
</PageHeader>
{#if remove.error}<Notice tone="danger">{remove.error}</Notice>{/if}
{#if project && renaming}
	<Section title={t('workloads.displayName')}>
		<DisplayNameForm
			{name}
			value={project.display_name}
			busy={rename.busy}
			error={rename.error}
			onSave={saveDisplayName}
			onCancel={() => (renaming = false)}
		/>
	</Section>
{/if}

<AsyncState {loading} error={loadError}>
	{#if project}
		<p class="muted small">
			{project.internal_network ? t('workloads.sharedPrivateNetwork') : t('workloads.noPrivateNetwork')}
		</p>
	{/if}

	<Section title={t('workloads.services')}>
		{#snippet actions()}
			{#if admin && !creating && !choosing}<Button variant="primary" onclick={() => (choosing = true)}>{t('workloads.newService')}</Button>{/if}
		{/snippet}
		{#if choosing}
			<ServicePathChooser
				onFromImage={() => startCreating('image')}
				onFromGithub={github.available ? () => startCreating('github') : undefined}
				onCancel={() => (choosing = false)}
			/>
		{:else if creating}
			<ServiceForm
				bind:draft
				mode="create"
				{errors}
				busy={create.busy}
				error={create.error}
				onSubmit={createService}
				github={github.available ? github : undefined}
				onCancel={() => {
					creating = false;
					draft = emptyDraft();
					errors = {};
				}}
			/>
		{:else if services.length === 0}
			<p class="muted small">{t('workloads.noServices')}</p>
		{:else}
			<div class="table-wrap">
				<table>
					<thead
					><tr
						><th>{t('workloads.service')}</th><th>{t('workloads.image')}</th><th>{t('workloads.tier')}</th><th
							>{t('workloads.state')}</th
						><th>{t('workloads.domains')}</th></tr
					></thead
				>
					<tbody>
						{#each services as service (service.id)}
							<tr>
								<td><a href={servicePath(name, service.name)}>{service.name}</a></td>
								<td class="mono small break">{service.image}</td>
								<td>{tv('tier', service.tier)}</td>
								<td>
									<Badge tone={stateTone(service)}>{service.shed ? t('state.shed') : tv('state', service.desired_state)}</Badge>
								</td>
								<td class="small break">{service.domains.join(', ') || (service.port ? '—' : t('workloads.internal'))}</td>
							</tr>
						{/each}
					</tbody>
				</table>
			</div>
		{/if}
	</Section>

	<Section title={t('workloads.projectSecrets')}>
		<SecretsPanel
			{secrets}
			scope="project"
			busy={secretAction.busy}
			error={secretAction.error}
			onSet={admin ? setSecret : undefined}
			onDelete={admin ? deleteSecret : undefined}
		/>
	</Section>
</AsyncState>
