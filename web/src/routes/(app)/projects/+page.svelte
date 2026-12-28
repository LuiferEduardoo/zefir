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
	import { t } from '#lib/i18n/i18n.svelte.ts';
	import { Action } from '#lib/stores/action.svelte.ts';
	import { projectNames } from '#lib/stores/projects.svelte.ts';
	import { api, session } from '#lib/stores/session.svelte.ts';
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
	const admin = $derived(session.can('admin'));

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
			toasts.push(t('workloads.projectCreated', { name: project.name }));
			await goto(`/projects/${encodeURIComponent(project.name)}`);
		}
	}

	onMount(() => void load());
</script>

<PageHeader title={t('nav.projects')} subtitle={t('workloads.projectsSubtitle')}>
	{#snippet actions()}
		{#if admin}
			<Button onclick={() => goto('/compose')}>{t('compose.title')}</Button>
			<Button onclick={() => goto('/catalog')}>{t('catalog.newFromCatalog')}</Button>
		{/if}
	{/snippet}
</PageHeader>

<AsyncState {loading} error={loadError}>
	{#if projects.length === 0}
		<Notice>{admin ? t('workloads.noProjects') : t('workloads.noProjectsReadOnly')}</Notice>
	{:else}
		<div class="table-wrap">
			<table>
				<thead
				><tr
					><th>{t('workloads.project')}</th><th>{t('workloads.services')}</th><th>{t('workloads.internalNetwork')}</th><th
						>{t('workloads.created')}</th
					></tr
				></thead
			>
				<tbody>
					{#each projects as project (project.id)}
						<tr>
							<td>
								<a href="/projects/{encodeURIComponent(project.name)}"
									><ProjectName name={project.name} displayName={project.display_name} /></a
								>
							</td>
							<td>{counts[project.name] ?? '—'}</td>
							<td>{project.internal_network ? t('common.yes') : t('common.no')}</td>
							<td class="small"><Time at={project.created_at} /></td>
						</tr>
					{/each}
				</tbody>
			</table>
		</div>
	{/if}
</AsyncState>

{#if admin}
	<Section title={t('workloads.newProject')}>
		<form class="stack" onsubmit={submit} novalidate>
			<div class="grid">
				<TextField
					label={t('workloads.name')}
					spellcheck={false}
					hint={t('workloads.slugHint')}
					error={nameError}
					bind:value={name}
				/>
				<TextField
					label={t('workloads.displayNameOptional')}
					maxlength={DISPLAY_NAME_MAX}
					hint={t('workloads.displayNameOptionalHint')}
					error={displayNameError}
					bind:value={displayName}
				/>
			</div>
			<label class="row small">
				<input type="checkbox" bind:checked={internalNetwork} />
				{t('workloads.privateNetworkCheckbox')}
			</label>
			{#if create.error}<Notice tone="danger">{create.error}</Notice>{/if}
			<div><Button type="submit" variant="primary" busy={create.busy}>{t('workloads.createProject')}</Button></div>
		</form>
	</Section>
{/if}
