<script lang="ts">
	import type { ComposePreview } from '../../api/types.ts';
	import { toggled, type ComposeErrors, type ComposeFields } from '../../compose.ts';
	import { t } from '../../i18n/i18n.svelte.ts';
	import { DISPLAY_NAME_MAX } from '../../validation.ts';
	import Button from '../atoms/Button.svelte';
	import Field from '../molecules/Field.svelte';
	import Notice from '../molecules/Notice.svelte';
	import TextField from '../molecules/TextField.svelte';
	import ComposeTextArea from '../molecules/ComposeTextArea.svelte';

	interface Props {
		fields: ComposeFields;
		errors: ComposeErrors;
		/** Names of the nodes that can run services; a picker is shown for two or more. */
		nodes: readonly string[];
		/** The last preview: the env files and profiles the file names. */
		preview: ComposePreview | null;
		busy: boolean;
		error: string | null;
		onPreview: () => void;
	}

	let { fields = $bindable(), errors, nodes, preview, busy, error, onPreview }: Props = $props();

	const uid = $props.id();
	/** The name the file gives itself, unless it is the one already chosen. */
	const suggested = $derived(preview?.suggested_name === fields.project.trim() ? null : preview?.suggested_name);

	function submit(event: SubmitEvent) {
		event.preventDefault();
		onPreview();
	}
</script>

<form class="stack" onsubmit={submit} novalidate autocomplete="off">
	<div class="grid">
		<div class="stack tight">
			<TextField
				label={t('catalog.projectName')}
				spellcheck="false"
				autocapitalize="off"
				hint={t('catalog.projectNameHint')}
				error={errors.project}
				bind:value={fields.project}
			/>
			{#if suggested}
				<div>
					<Button size="sm" onclick={() => (fields.project = suggested)}>
						{t('compose.suggestedName', { name: suggested })}
					</Button>
				</div>
			{/if}
		</div>
		<TextField
			label={t('workloads.displayNameOptional')}
			maxlength={DISPLAY_NAME_MAX}
			error={errors.displayName}
			bind:value={fields.displayName}
		/>
		{#if nodes.length > 1}
			<Field label={t('catalog.node')} for="compose-node-{uid}" hint={t('compose.nodeHint')}>
				<select id="compose-node-{uid}" bind:value={fields.node}>
					<option value="">{t('catalog.defaultNode')}</option>
					{#each nodes as node (node)}<option value={node}>{node}</option>{/each}
				</select>
			</Field>
		{/if}
	</div>
	<ComposeTextArea
		label={t('compose.file')}
		hint={t('compose.fileHint')}
		error={errors.file}
		rows={16}
		placeholder={'services:\n  web:\n    image: …'}
		accept=".yml,.yaml"
		bind:value={fields.file}
	/>
	<ComposeTextArea
		label={t('compose.env')}
		hint={t('compose.envHint')}
		error={errors.env}
		placeholder="DB_PASSWORD=…"
		bind:value={fields.env}
	/>
	{#each preview?.env_files ?? [] as file (file.path)}
		<ComposeTextArea
			label={t('compose.envFile', { path: file.path })}
			hint={file.required ? t('compose.envFileRequired') : t('compose.envFileOptional')}
			error={errors.envFiles?.[file.path]}
			bind:value={() => fields.envFiles[file.path] ?? '', (text) => (fields.envFiles[file.path] = text)}
		/>
	{/each}
	{#if preview?.profiles.length}
		<fieldset>
			<legend>{t('compose.profiles')}</legend>
			{#each preview.profiles as profile (profile)}
				<label class="row small">
					<input
						type="checkbox"
						checked={fields.profiles.includes(profile)}
						onchange={(e) => (fields.profiles = toggled(fields.profiles, profile, e.currentTarget.checked))}
					/>
					<span class="mono">{profile}</span>
				</label>
			{/each}
			<span class="small muted">{t('compose.profilesHint')}</span>
		</fieldset>
	{/if}
	{#if error}<Notice tone="danger">{error}</Notice>{/if}
	{#if Object.keys(errors).length}<Notice tone="danger">{t('compose.checkErrors')}</Notice>{/if}
	<div>
		<Button type="submit" variant="primary" {busy}>
			{preview ? t('compose.updatePreview') : t('compose.preview')}
		</Button>
	</div>
</form>

<style>
	.tight {
		gap: 0.4rem;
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
	legend {
		font-size: 0.85rem;
		font-weight: 600;
		padding: 0 0.25rem;
	}
</style>
