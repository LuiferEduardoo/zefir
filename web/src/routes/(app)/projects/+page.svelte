<script lang="ts">
	import type { Project } from '#lib/api/types.ts';
	import Button from '#lib/components/atoms/Button.svelte';
	import ProjectName from '#lib/components/atoms/ProjectName.svelte';
	import Time from '#lib/components/atoms/Time.svelte';
	import AsyncState from '#lib/components/molecules/AsyncState.svelte';
	import Notice from '#lib/components/molecules/Notice.svelte';
	import PageHeader from '#lib/components/molecules/PageHeader.svelte';
	import Section from '#lib/components/molecules/Section.svelte';
	import TextField from '#lib/components/molecules/TextField.svelte';
	import { Action } from '#lib/stores/action.svelte.ts';
	import { projectNames } from '#lib/stores/projects.svelte.ts';
	import { api } from '#lib/stores/session.svelte.ts';
	import { toasts } from '#lib/stores/toasts.svelte.ts';
	import { DISPLAY_NAME_MAX, validateDisplayName, validateSlug } from '#lib/validation.ts';
	import { goto } from '$app/navigation';
	import { onMount } from 'svelte';

	let projects = $state<Project[]>([]);
	let counts = $state<Record<string, number>>({});
	let loading = $state(true);
	let loadError = $state<unknown>(null);

	let name = $state('');
	let displayName = $state('');
	const displayNameError = $derived(validateDisplayName(displayName));
	let internalNetwork = $state(false);
	let touched = $state(false);
	const nameError = $derived(touched ? validateSlug(name) : null);
	const create = new Action();

	async function load() {
		try {
			projects = await api.projects.list();
			projectNames.setAll(projects);
			const lists = await Promise.all(projects.map((p) => api.services.list(p.name).catch(() => [])));
			counts = Object.fromEntries(projects.map((p, i) => [p.name, lists[i].length]));
			loadError = null;
		} catch (e) {
			loadError = e;
		} finally {
			loading = false;
		}
	}

	async function submit(event: SubmitEvent) {
		event.preventDefault();
		touched = true;
		if (validateSlug(name) || displayNameError) return;
		const label = displayName.trim();
		const project = await create.run(() =>
			api.projects.create({ name: name.trim(), display_name: label || null, internal_network: internalNetwork })
		);
		if (project) {
			projectNames.remember(project);
			toasts.push(`Project ${project.name} created.`);
			await goto(`/projects/${encodeURIComponent(project.name)}`);
		}
	}

	onMount(() => void load());
</script>

<PageHeader title="Projects" subtitle="Projects group services that share secrets and, optionally, a private network." />

<AsyncState {loading} error={loadError}>
	{#if projects.length === 0}
		<Notice>No projects yet. Create one below, then add services to it.</Notice>
	{:else}
		<div class="table-wrap">
			<table>
				<thead><tr><th>Project</th><th>Services</th><th>Internal network</th><th>Created</th></tr></thead>
				<tbody>
					{#each projects as project (project.id)}
						<tr>
							<td>
								<a href="/projects/{encodeURIComponent(project.name)}"
									><ProjectName name={project.name} displayName={project.display_name} /></a
								>
							</td>
							<td>{counts[project.name] ?? '—'}</td>
							<td>{project.internal_network ? 'yes' : 'no'}</td>
							<td class="small"><Time at={project.created_at} /></td>
						</tr>
					{/each}
				</tbody>
			</table>
		</div>
	{/if}
</AsyncState>

<Section title="New project">
	<form class="stack" onsubmit={submit} novalidate>
		<div class="grid">
			<TextField
				label="Name"
				spellcheck={false}
				hint="Lowercase letters, digits and '-', up to 20 characters."
				error={nameError}
				bind:value={name}
			/>
			<TextField
				label="Display name (optional)"
				maxlength={DISPLAY_NAME_MAX}
				hint="A label shown instead of the name; it can be changed later."
				error={displayNameError}
				bind:value={displayName}
			/>
		</div>
		<label class="row small">
			<input type="checkbox" bind:checked={internalNetwork} />
			Private network shared by the project's services
		</label>
		{#if create.error}<Notice tone="danger">{create.error}</Notice>{/if}
		<div><Button type="submit" variant="primary" busy={create.busy}>Create project</Button></div>
	</form>
</Section>
