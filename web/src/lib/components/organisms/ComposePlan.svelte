<script lang="ts">
	import type { ComposePreview } from '../../api/types.ts';
	import {
		sortFindings,
		toggled,
		unknownChoices,
		type ComposeErrors,
		type ComposeFields
	} from '../../compose.ts';
	import { t, tn } from '../../i18n/i18n.svelte.ts';
	import Button from '../atoms/Button.svelte';
	import Notice from '../molecules/Notice.svelte';
	import ComposeFindings from './ComposeFindings.svelte';
	import ComposeServiceCard from './ComposeServiceCard.svelte';

	interface Props {
		preview: ComposePreview;
		/** With an entry for every service of the preview. */
		fields: ComposeFields;
		errors: ComposeErrors;
		/** Whether the form changed after the preview. */
		stale: boolean;
		/** While previewing. */
		previewing: boolean;
		/** While creating. */
		busy: boolean;
		error: string | null;
		onPreview: () => void;
		/** Drops the choices that match nothing in the file. */
		onForget: () => void;
		onCreate: () => void;
	}

	let {
		preview,
		fields = $bindable(),
		errors,
		stale,
		previewing,
		busy,
		error,
		onPreview,
		onForget,
		onCreate
	}: Props = $props();

	const findings = $derived(sortFindings(preview));
	const hostPaths = $derived(Object.keys(preview.host_paths));
	const emptyVolumes = $derived(Object.keys(preview.empty_volumes));
</script>

<div class="stack">
	{#if findings.blockers.length || preview.conflicts.length}
		<Notice tone="danger" title={t('compose.blockersTitle')}>
			<div class="stack inner">
				{#if preview.conflicts.length}
					<ul class="conflicts">
						{#each preview.conflicts as conflict (conflict)}<li>{conflict}</li>{/each}
					</ul>
				{/if}
				{#if findings.blockers.length}<ComposeFindings findings={findings.blockers} showService />{/if}
				{#if unknownChoices(preview).length}
					<div><Button size="sm" onclick={onForget} disabled={previewing}>{t('compose.forget')}</Button></div>
				{/if}
			</div>
		</Notice>
	{:else}
		<Notice tone="success">{t('compose.ready')}</Notice>
	{/if}

	{#if hostPaths.length}
		<fieldset class="warn">
			<legend>{t('compose.hostPathsTitle')}</legend>
			<span class="small">{t('compose.hostPathsHint')}</span>
			{#each hostPaths as path (path)}
				<label class="row small">
					<input
						type="checkbox"
						checked={fields.hostPaths.includes(path)}
						onchange={(e) => (fields.hostPaths = toggled(fields.hostPaths, path, e.currentTarget.checked))}
					/>
					<span class="mono break">{t('compose.hostPath', { path })}</span>
				</label>
			{/each}
		</fieldset>
	{/if}
	{#if emptyVolumes.length}
		<fieldset>
			<legend>{t('compose.emptyVolumesTitle')}</legend>
			<span class="small muted">{t('compose.emptyVolumesHint')}</span>
			{#each emptyVolumes as path (path)}
				<label class="row small">
					<input
						type="checkbox"
						checked={fields.emptyVolumes.includes(path)}
						onchange={(e) => (fields.emptyVolumes = toggled(fields.emptyVolumes, path, e.currentTarget.checked))}
					/>
					<span class="break">{t('compose.emptyVolume', { path })}</span>
				</label>
			{/each}
		</fieldset>
	{/if}

	{#each preview.services as service (service.name)}
		{#if fields.services[service.name]}
			<ComposeServiceCard
				{service}
				findings={findings.services[service.name]}
				errors={errors.ports?.[service.name]}
				bind:fields={fields.services[service.name]}
			/>
		{/if}
	{/each}

	{#if findings.file.length || preview.hidden_findings || preview.internal_network}
		<div class="stack inner">
			<h3>{t('compose.notesTitle')}</h3>
			{#if preview.internal_network}<p class="small">{t('compose.internalNetwork')}</p>{/if}
			<ComposeFindings findings={findings.file} showService />
			{#if preview.hidden_findings}<p class="small muted">{tn('compose.hidden', preview.hidden_findings)}</p>{/if}
		</div>
	{/if}
	{#if preview.deploy_order.length}
		<div class="stack inner">
			<h3>{t('compose.orderTitle')}</h3>
			<ol class="small mono">
				{#each preview.deploy_order as level, i (i)}<li>{level.join(', ')}</li>{/each}
			</ol>
		</div>
	{/if}

	{#if stale}<Notice tone="warning">{t('compose.stale')}</Notice>{/if}
	{#if error}<Notice tone="danger">{error}</Notice>{/if}
	<div class="row">
		<Button onclick={onPreview} busy={previewing} disabled={busy}>{t('compose.updatePreview')}</Button>
		<Button variant="primary" {busy} disabled={stale || previewing || !preview.digest} onclick={onCreate}>
			{t('compose.create')}
		</Button>
		<span class="small muted">{t('compose.createHint')}</span>
	</div>
</div>

<style>
	.inner {
		gap: 0.5rem;
	}
	p {
		margin: 0;
	}
	.conflicts,
	ol {
		margin: 0;
		padding-left: 1.4rem;
	}
	fieldset {
		border: 1px solid var(--border);
		border-radius: var(--radius-sm);
		padding: 0.6rem 0.75rem 0.75rem;
		display: flex;
		flex-direction: column;
		gap: 0.4rem;
		min-width: 0;
		margin: 0;
	}
	.warn {
		border-color: var(--warning);
	}
	legend {
		font-size: 0.85rem;
		font-weight: 600;
		padding: 0 0.25rem;
	}
	label {
		flex-wrap: nowrap;
	}
</style>
