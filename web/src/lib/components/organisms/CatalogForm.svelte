<script lang="ts">
	import type { Template } from '../../api/types.ts';
	import type { CatalogErrors, CatalogFields } from '../../catalog-form.ts';
	import { inputRequired } from '../../catalog-form.ts';
	import { localized } from '../../catalog.ts';
	import { i18n, t } from '../../i18n/i18n.svelte.ts';
	import { DISPLAY_NAME_MAX } from '../../validation.ts';
	import Button from '../atoms/Button.svelte';
	import Field from '../molecules/Field.svelte';
	import Notice from '../molecules/Notice.svelte';
	import TextField from '../molecules/TextField.svelte';

	interface Props {
		template: Template;
		fields: CatalogFields;
		errors: CatalogErrors;
		/** Names of the nodes that can run services; a picker is shown for two or more. */
		nodes: readonly string[];
		busy: boolean;
		error: string | null;
		onSubmit: () => void;
	}

	let { template, fields = $bindable(), errors, nodes, busy, error, onSubmit }: Props = $props();

	const uid = $props.id();

	function submit(event: SubmitEvent) {
		event.preventDefault();
		onSubmit();
	}
</script>

<form class="stack" onsubmit={submit} novalidate autocomplete="off">
	<div class="grid">
		<TextField
			label={t('catalog.projectName')}
			spellcheck="false"
			autocapitalize="off"
			hint={t('catalog.projectNameHint')}
			error={errors.project}
			bind:value={fields.project}
		/>
		<TextField
			label={t('catalog.displayName')}
			maxlength={DISPLAY_NAME_MAX}
			error={errors.displayName}
			bind:value={fields.displayName}
		/>
		{#if template.needs_domain}
			<TextField
				label={t('catalog.domain')}
				placeholder="app.example.com"
				spellcheck="false"
				autocapitalize="off"
				required
				hint={t('catalog.domainHint')}
				error={errors.domain}
				bind:value={fields.domain}
			/>
		{/if}
		{#if nodes.length > 1}
			<Field label={t('catalog.node')} for="catalog-node-{uid}" hint={t('catalog.nodeHint')} error={errors.node}>
				<select id="catalog-node-{uid}" bind:value={fields.node}>
					<option value="">{t('catalog.defaultNode')}</option>
					{#each nodes as node (node)}<option value={node}>{node}</option>{/each}
				</select>
			</Field>
		{/if}
		{#each template.inputs as input (input.key)}
			<TextField
				label={localized(input.label, i18n.locale)}
				type={input.kind === 'email' ? 'email' : 'text'}
				spellcheck="false"
				required={inputRequired(input)}
				error={errors.inputs?.[input.key]}
				bind:value={fields.inputs[input.key]}
			/>
		{/each}
	</div>
	{#if error}<Notice tone="danger">{error}</Notice>{/if}
	<div><Button type="submit" variant="primary" {busy}>{t('catalog.deploy')}</Button></div>
</form>
