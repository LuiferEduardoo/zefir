<script lang="ts">
	import { TIERS } from '../../api/types.ts';
	import { t, tv } from '../../i18n/i18n.svelte.ts';
	import type { GithubFormOptions } from '../../github-picker.svelte.ts';
	import type { DraftErrors, ServiceDraft } from '../../service-form.ts';
	import Button from '../atoms/Button.svelte';
	import ArgvField from '../molecules/ArgvField.svelte';
	import EnvEditor from '../molecules/EnvEditor.svelte';
	import Field from '../molecules/Field.svelte';
	import ListEditor from '../molecules/ListEditor.svelte';
	import Notice from '../molecules/Notice.svelte';
	import TextField from '../molecules/TextField.svelte';
	import GitSourceFields from './GitSourceFields.svelte';

	interface Props {
		draft: ServiceDraft;
		mode: 'create' | 'update';
		errors: DraftErrors;
		busy: boolean;
		error: string | null;
		onSubmit: () => void;
		onCancel?: () => void;
		/** Known node names and tags, suggested in the placement fields. */
		nodeNames?: readonly string[];
		nodeTags?: readonly string[];
		/**
		 * GitHub sources are available: offer the source selector with these
		 * pickers. A service already built from GitHub shows it anyway.
		 */
		github?: GithubFormOptions;
	}

	let {
		draft = $bindable(),
		mode,
		errors,
		busy,
		error,
		onSubmit,
		onCancel,
		nodeNames = [],
		nodeTags = [],
		github
	}: Props = $props();

	const showSource = $derived(!!github || draft.source.kind === 'github');
	const fromGithub = $derived(draft.source.kind === 'github');

	const uid = $props.id();

	function submit(event: SubmitEvent) {
		event.preventDefault();
		onSubmit();
	}
</script>

<form class="stack" onsubmit={submit} novalidate>
	{#if showSource}
		<fieldset class="stack probe">
			<legend>{t('git.source')}</legend>
			<div class="row sources" role="radiogroup" aria-label={t('git.source')}>
				<label class="row small">
					<input type="radio" name="source-{uid}" value="image" bind:group={draft.source.kind} />
					{t('git.sourceImage')}
				</label>
				<label class="row small">
					<input type="radio" name="source-{uid}" value="github" bind:group={draft.source.kind} />
					{t('git.sourceGithub')}
				</label>
			</div>
			<span class="small muted">{fromGithub ? t('git.sourceGithubHint') : t('git.sourceImageHint')}</span>
			{#if fromGithub}
				<GitSourceFields bind:source={draft.source} {errors} {github} />
			{/if}
		</fieldset>
	{/if}
	<div class="grid two">
		{#if mode === 'create'}
			<TextField
				label={t('workloads.name')}
				required
				spellcheck={false}
				hint={t('workloads.slugHint')}
				error={errors.name}
				bind:value={draft.name}
			/>
		{/if}
		<TextField
			label={t('workloads.image')}
			required={!fromGithub}
			spellcheck={false}
			placeholder={fromGithub ? '' : 'ghcr.io/acme/api:1.4.0'}
			hint={fromGithub ? t('git.imageOptional') : t('workloads.imageHint')}
			error={errors.image}
			bind:value={draft.image}
		/>
		<Field label={t('workloads.tier')} for="tier-{uid}" hint={tv('workloads.tierHelp', draft.tier)}>
			<select id="tier-{uid}" bind:value={draft.tier}>
				{#each TIERS as tier (tier)}<option value={tier}>{tv('tier', tier)}</option>{/each}
			</select>
		</Field>
		<TextField
			label={t('workloads.publicPort')}
			inputmode="numeric"
			placeholder={t('workloads.publicPortPlaceholder')}
			hint={t('workloads.publicPortHint')}
			error={errors.port}
			bind:value={draft.port}
		/>
		<TextField
			label={t('workloads.stopGracePeriod')}
			inputmode="numeric"
			hint={t('workloads.stopGraceHint')}
			error={errors.stopGraceSecs}
			bind:value={draft.stopGraceSecs}
		/>
	</div>

	<ListEditor
		label={t('workloads.domains')}
		placeholder="api.example.com"
		addLabel={t('workloads.addDomain')}
		hint={t('workloads.domainsHint')}
		error={errors.domains}
		bind:items={draft.domains}
	/>

	<EnvEditor bind:rows={draft.env} errorFor={(i) => errors[`env.${i}`]} />

	<ListEditor
		label={t('workloads.secrets')}
		placeholder="DATABASE_URL"
		addLabel={t('workloads.addSecretReference')}
		hint={t('workloads.secretsHint')}
		itemErrors={(i) => errors[`secrets.${i}`]}
		bind:items={draft.secrets}
	/>

	<fieldset class="stack probe">
		<legend>{t('workloads.readinessProbe')}</legend>
		<label class="row small">
			<input type="checkbox" bind:checked={draft.probeEnabled} />
			{t('workloads.customProbe')}
		</label>
		{#if draft.probeEnabled}
			<div class="grid two">
				<Field label={t('workloads.kind')} for="probe-kind-{uid}">
					<select id="probe-kind-{uid}" bind:value={draft.probe.kind}>
						<option value="http">HTTP (2xx/3xx)</option>
						<option value="tcp">TCP</option>
					</select>
				</Field>
				{#if draft.probe.kind === 'http'}
					<TextField label={t('workloads.path')} error={errors['probe.path']} bind:value={draft.probe.path} />
				{/if}
				<TextField
					label={t('workloads.port')}
					inputmode="numeric"
					placeholder={t('workloads.probePortPlaceholder')}
					error={errors['probe.port']}
					bind:value={draft.probe.port}
				/>
				<TextField label={t('workloads.interval')} inputmode="numeric" error={errors['probe.interval_ms']} bind:value={draft.probe.intervalMs} />
				<TextField label={t('workloads.timeout')} inputmode="numeric" error={errors['probe.timeout_ms']} bind:value={draft.probe.timeoutMs} />
				<TextField
					label={t('workloads.healthyThreshold')}
					inputmode="numeric"
					error={errors['probe.healthy_threshold']}
					bind:value={draft.probe.healthyThreshold}
				/>
				<TextField
					label={t('workloads.unhealthyThreshold')}
					inputmode="numeric"
					error={errors['probe.unhealthy_threshold']}
					bind:value={draft.probe.unhealthyThreshold}
				/>
			</div>
		{/if}
	</fieldset>

	<fieldset class="stack probe">
		<legend>{t('workloads.placement')}</legend>
		<Field
			label={t('workloads.runsOn')}
			for="placement-{uid}"
			hint={draft.placement.kind === 'default'
				? t('workloads.placementDefaultHint')
				: draft.placement.kind === 'tags'
					? t('workloads.placementTagsHint')
					: undefined}
		>
			<select id="placement-{uid}" bind:value={draft.placement.kind}>
				<option value="default">{t('workloads.defaultNode')}</option>
				<option value="node">{t('workloads.oneNode')}</option>
				<option value="tags">{t('workloads.nodesWithTags')}</option>
			</select>
		</Field>
		{#if draft.placement.kind === 'node'}
			<TextField
				label={t('workloads.node')}
				spellcheck={false}
				placeholder="edge-1"
				list="placement-nodes-{uid}"
				error={errors.placement}
				bind:value={draft.placement.node}
			/>
			<datalist id="placement-nodes-{uid}">
				{#each nodeNames as name (name)}<option value={name}></option>{/each}
			</datalist>
		{:else if draft.placement.kind === 'tags'}
			<TextField
				label={t('workloads.tags')}
				spellcheck={false}
				placeholder="prod, arm64"
				hint={nodeTags.length ? t('workloads.knownTags', { tags: nodeTags.join(', ') }) : t('workloads.tagsSeparated')}
				error={errors.placement}
				bind:value={draft.placement.tags}
			/>
		{/if}
		{#if mode === 'update'}
			<span class="small muted">{t('workloads.placementUpdateNote')}</span>
		{/if}
	</fieldset>

	<ArgvField
		label={t('workloads.migrationCommand')}
		id="migrate-{uid}"
		placeholder="npm run migrate"
		hint={t('workloads.migrationHint')}
		error={errors.migrateCmd}
		bind:value={draft.migrateCmd}
	/>

	<ArgvField
		label={t('workloads.containerCommand')}
		id="command-{uid}"
		placeholder={t('workloads.containerCommandPlaceholder')}
		hint={t('workloads.containerCommandHint')}
		error={errors.command}
		bind:value={draft.command}
	/>

	<Field
		label={t('workloads.volumes')}
		for="volumes-{uid}"
		hint={t('workloads.volumesHint')}
		error={errors.volumes}
	>
		<textarea
			id="volumes-{uid}"
			class="mono"
			rows="3"
			spellcheck="false"
			placeholder="pgdata:/var/lib/postgresql/data"
			bind:value={draft.volumes}
		></textarea>
	</Field>

	{#if Object.keys(errors).length}<Notice tone="danger">{t('workloads.fixFields')}</Notice>{/if}
	{#if error}<Notice tone="danger">{error}</Notice>{/if}
	<div class="row">
		<Button type="submit" variant="primary" {busy}>{mode === 'create' ? t('workloads.createService') : t('workloads.saveChanges')}</Button>
		{#if onCancel}<Button variant="ghost" onclick={onCancel}>{t('common.cancel')}</Button>{/if}
	</div>
</form>

<style>
	.two {
		grid-template-columns: repeat(auto-fit, minmax(min(100%, 220px), 1fr));
	}
	fieldset {
		border: 1px solid var(--border);
		border-radius: var(--radius-sm);
		padding: 0.6rem 0.75rem 0.75rem;
		margin: 0;
		min-width: 0;
	}
	.probe {
		gap: 0.6rem;
	}
	.sources {
		gap: 1rem;
	}
	legend {
		font-size: 0.85rem;
		font-weight: 600;
		padding: 0 0.25rem;
	}
</style>
