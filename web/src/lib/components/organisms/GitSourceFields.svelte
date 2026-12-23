<script lang="ts">
	import { t } from '../../i18n/i18n.svelte.ts';
	import type { GithubFormOptions } from '../../github-picker.svelte.ts';
	import { pickInstallation, pickRepository, type DraftErrors, type SourceDraft } from '../../service-form.ts';
	import Field from '../molecules/Field.svelte';
	import ListEditor from '../molecules/ListEditor.svelte';
	import Notice from '../molecules/Notice.svelte';
	import TextField from '../molecules/TextField.svelte';

	interface Props {
		source: SourceDraft;
		errors: DraftErrors;
		/** What to pick from; `undefined` shows the current values only. */
		github?: GithubFormOptions;
	}

	let { source = $bindable(), errors, github }: Props = $props();

	const uid = $props.id();

	const installations = $derived(github?.installations ?? []);
	// The current values stay choosable while the lists load (or fail).
	const repositoryNames = $derived.by(() => {
		const names = (github?.repositories ?? []).map((r) => r.full_name);
		return source.repository && !names.includes(source.repository) ? [source.repository, ...names] : names;
	});
	const branches = $derived.by(() => {
		const list = [...(github?.branches ?? [])];
		return source.branch && !list.includes(source.branch) ? [source.branch, ...list] : list;
	});
	const privateRepos = $derived(new Set((github?.repositories ?? []).filter((r) => r.private).map((r) => r.full_name)));

	function chooseInstallation(event: Event) {
		const value = (event.currentTarget as HTMLSelectElement).value;
		const option = installations.find((i) => String(i.id) === value) ?? null;
		pickInstallation(source, option);
		if (option) github?.onInstallation(option.id);
	}

	function chooseRepository(event: Event) {
		const value = (event.currentTarget as HTMLSelectElement).value;
		const repository = github?.repositories.find((r) => r.full_name === value) ?? null;
		if (!repository) return;
		pickRepository(source, repository);
		if (source.installationId !== null) github?.onRepository(source.installationId, repository.full_name);
	}
</script>

<div class="stack fields">
	{#if github && installations.length === 0}
		<Notice tone="warning">{t('git.noInstallationsForm')} <a href="/settings/git-sources">{t('nav.gitSources')}</a></Notice>
	{/if}
	<div class="grid two">
		<Field label={t('git.installation')} for="installation-{uid}" error={errors['source.installation']}>
			<select id="installation-{uid}" value={source.installationId === null ? '' : String(source.installationId)} onchange={chooseInstallation}>
				<option value="" disabled>{t('git.installationPlaceholder')}</option>
				{#if source.installationId !== null && !installations.some((i) => i.id === source.installationId)}
					<option value={String(source.installationId)}>{source.installationId}</option>
				{/if}
				{#each installations as installation (installation.id)}
					<option value={String(installation.id)} disabled={installation.suspended}>{installation.label}</option>
				{/each}
			</select>
		</Field>
		<Field
			label={t('git.repository')}
			for="repository-{uid}"
			hint={github?.loadingRepositories ? t('common.loading') : undefined}
			error={errors['source.repository']}
		>
			<select id="repository-{uid}" value={source.repository} onchange={chooseRepository} disabled={source.installationId === null}>
				<option value="" disabled>{t('git.repositoryPlaceholder')}</option>
				{#each repositoryNames as name (name)}
					<option value={name}>{privateRepos.has(name) ? `${name} (${t('git.private')})` : name}</option>
				{/each}
			</select>
		</Field>
		<Field
			label={t('git.branch')}
			for="branch-{uid}"
			hint={github?.loadingBranches ? t('common.loading') : t('git.branchHint')}
			error={errors['source.branch']}
		>
			<select id="branch-{uid}" bind:value={source.branch} disabled={!source.repository}>
				{#each branches as branch (branch)}<option value={branch}>{branch}</option>{/each}
			</select>
		</Field>
		<TextField
			label={t('git.dockerfile')}
			spellcheck={false}
			placeholder="Dockerfile"
			hint={t('git.dockerfileHint')}
			error={errors['source.dockerfile']}
			bind:value={source.dockerfile}
		/>
		<TextField
			label={t('git.context')}
			spellcheck={false}
			placeholder="."
			hint={t('git.contextHint')}
			error={errors['source.context']}
			bind:value={source.context}
		/>
	</div>
	{#if github?.error}<Notice tone="danger">{github.error}</Notice>{/if}

	<Field label={t('git.buildArgs')} for="build-args-{uid}" hint={t('git.buildArgsHint')} error={errors['source.buildArgs']}>
		<textarea
			id="build-args-{uid}"
			class="mono"
			rows="3"
			spellcheck="false"
			placeholder="NODE_ENV=production"
			bind:value={source.buildArgs}
		></textarea>
	</Field>

	<ListEditor
		label={t('git.buildSecrets')}
		placeholder="NPM_TOKEN"
		addLabel={t('git.addBuildSecret')}
		hint={t('git.buildSecretsHint')}
		itemErrors={(i) => errors[`source.buildSecrets.${i}`]}
		bind:items={source.buildSecrets}
	/>

	<label class="row small">
		<input type="checkbox" bind:checked={source.autoDeploy} />
		{t('git.autoDeploy')}
		<span class="muted">— {t('git.autoDeployHint')}</span>
	</label>
</div>

<style>
	.fields {
		gap: 0.6rem;
	}
	.two {
		grid-template-columns: repeat(auto-fit, minmax(min(100%, 220px), 1fr));
	}
</style>
