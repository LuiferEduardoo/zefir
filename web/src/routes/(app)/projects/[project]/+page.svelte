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
	import { draftToBody, emptyDraft, type DraftErrors } from '#lib/service-form.ts';
	import { Action } from '#lib/stores/action.svelte.ts';
	import { projectNames } from '#lib/stores/projects.svelte.ts';
	import { api } from '#lib/stores/session.svelte.ts';
	import { toasts } from '#lib/stores/toasts.svelte.ts';

	const name = $derived(page.params.project ?? '');

	let project = $state<Project | null>(null);
	let services = $state<Service[]>([]);
	let secrets = $state<MaskedSecret[]>([]);
	let loading = $state(true);
	let loadError = $state<unknown>(null);

	let creating = $state(false);
	let draft = $state(emptyDraft());
	let errors = $state<DraftErrors>({});
	const create = new Action();
	const secretAction = new Action();
	const remove = new Action();
	const rename = new Action();
	let renaming = $state(false);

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
			toasts.push(`Service ${service.name} created. Deploy it to start it.`);
			await goto(servicePath(name, service.name));
		}
	}

	async function setSecret(key: string, value: string): Promise<boolean> {
		const saved = await secretAction.run(() => api.secrets.setProject(name, key, value));
		if (!saved) return false;
		secrets = [...secrets.filter((s) => s.key !== key), saved].sort((a, b) => a.key.localeCompare(b.key));
		toasts.push(`Secret ${key} saved.`);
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
		toasts.push(saved.display_name ? `Project ${name} renamed to ${saved.display_name}.` : `Display name of ${name} removed.`);
	}

	async function deleteProject() {
		const ok = await remove.run(async () => {
			await api.projects.remove(name);
			return true;
		});
		if (ok) {
			toasts.push(`Project ${name} deleted.`);
			await goto('/projects');
		}
	}

	const stateTone = (s: Service) => (s.shed ? 'warning' : s.desired_state === 'running' ? 'success' : 'neutral');
</script>

<PageHeader
	title={project?.display_name || name}
	titleNote={project?.display_name ? name : undefined}
	breadcrumbs={[{ href: '/projects', label: 'Projects' }]}
>
	{#snippet actions()}
		{#if project && !renaming}<Button onclick={() => (renaming = true)}>Rename</Button>{/if}
		<ConfirmButton
			question="Delete project {name} and every service in it?"
			confirmLabel="Delete project"
			busy={remove.busy}
			onConfirm={deleteProject}>Delete project</ConfirmButton
		>
	{/snippet}
</PageHeader>
{#if remove.error}<Notice tone="danger">{remove.error}</Notice>{/if}
{#if project && renaming}
	<Section title="Display name">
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
			{project.internal_network ? 'Services share a private network.' : 'No private project network.'}
		</p>
	{/if}

	<Section title="Services">
		{#snippet actions()}
			{#if !creating}<Button variant="primary" onclick={() => (creating = true)}>New service</Button>{/if}
		{/snippet}
		{#if creating}
			<ServiceForm
				bind:draft
				mode="create"
				{errors}
				busy={create.busy}
				error={create.error}
				onSubmit={createService}
				onCancel={() => {
					creating = false;
					draft = emptyDraft();
					errors = {};
				}}
			/>
		{:else if services.length === 0}
			<p class="muted small">No services yet.</p>
		{:else}
			<div class="table-wrap">
				<table>
					<thead><tr><th>Service</th><th>Image</th><th>Tier</th><th>State</th><th>Domains</th></tr></thead>
					<tbody>
						{#each services as service (service.id)}
							<tr>
								<td><a href={servicePath(name, service.name)}>{service.name}</a></td>
								<td class="mono small break">{service.image}</td>
								<td>{service.tier}</td>
								<td>
									<Badge tone={stateTone(service)}>{service.shed ? 'shed' : service.desired_state}</Badge>
								</td>
								<td class="small break">{service.domains.join(', ') || (service.port ? '—' : 'internal')}</td>
							</tr>
						{/each}
					</tbody>
				</table>
			</div>
		{/if}
	</Section>

	<Section title="Project secrets">
		<SecretsPanel
			{secrets}
			scope="project"
			busy={secretAction.busy}
			error={secretAction.error}
			onSet={setSecret}
			onDelete={deleteSecret}
		/>
	</Section>
</AsyncState>
