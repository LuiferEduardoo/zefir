<script lang="ts">
	import { t } from '../../i18n/i18n.svelte.ts';
	import type { PolicyDraft } from '../../shedding-form.ts';
	import Button from '../atoms/Button.svelte';
	import Notice from '../molecules/Notice.svelte';
	import TextField from '../molecules/TextField.svelte';

	interface Props {
		draft: PolicyDraft;
		errors: Record<string, string>;
		source: 'config' | 'api';
		busy: boolean;
		error: string | null;
		/** Shows the policy without letting it change. */
		readonly?: boolean;
		onSave: () => void;
		onReset: () => void;
	}

	let { draft = $bindable(), errors, source, busy, error, readonly = false, onSave, onReset }: Props = $props();

	// Message keys only: the labels are translated in the markup.
	const groups = [
		{ key: 'expendable', title: 'ops.policy.expendable', memory: 'ops.policy.memoryAbove', cpu: 'ops.policy.cpuAbove' },
		{ key: 'normal', title: 'ops.policy.normal', memory: 'ops.policy.memoryAbove', cpu: 'ops.policy.cpuAbove' },
		{ key: 'recovery', title: 'ops.policy.recovery', memory: 'ops.policy.memoryBelow', cpu: 'ops.policy.cpuBelow' }
	] as const;
</script>

<form
	class="stack"
	novalidate
	onsubmit={(e) => {
		e.preventDefault();
		onSave();
	}}
>
	<label class="row small">
		<input type="checkbox" disabled={readonly} bind:checked={draft.enabled} />
		{t('ops.policy.enabled')}
	</label>
	{#each groups as group (group.key)}
		<fieldset>
			<legend>{t(group.title)}</legend>
			<div class="grid">
				<TextField
					disabled={readonly}
					label={t(group.memory)}
					inputmode="decimal"
					error={errors[`${group.key}.memory`]}
					bind:value={draft[group.key].memory}
				/>
				<TextField
					disabled={readonly}
					label={t(group.cpu)}
					inputmode="decimal"
					hint={group.key === 'recovery' ? undefined : t('ops.policy.cpuHint')}
					error={errors[`${group.key}.cpu`]}
					bind:value={draft[group.key].cpu}
				/>
				<TextField
					disabled={readonly}
					label={t('ops.policy.sustain')}
					inputmode="numeric"
					error={errors[`${group.key}.sustain`]}
					bind:value={draft[group.key].sustain}
				/>
			</div>
		</fieldset>
	{/each}
	<div class="grid">
		<TextField
			disabled={readonly}
			label={t('ops.policy.cooldown')}
			inputmode="numeric"
			hint={t('ops.policy.cooldownHint')}
			error={errors.cooldown}
			bind:value={draft.cooldown}
		/>
		<TextField
			disabled={readonly}
			label={t('ops.policy.stagger')}
			inputmode="numeric"
			hint={t('ops.policy.staggerHint')}
			error={errors.stagger}
			bind:value={draft.stagger}
		/>
	</div>
	{#if error}<Notice tone="danger">{error}</Notice>{/if}
	{#if !readonly}
		<div class="row">
			<Button type="submit" variant="primary" {busy}>{t('ops.policy.save')}</Button>
			{#if source === 'api'}
				<Button {busy} onclick={onReset}>{t('ops.policy.revert')}</Button>
			{/if}
		</div>
	{/if}
</form>

<style>
	fieldset {
		border: 1px solid var(--border);
		border-radius: var(--radius-sm);
		padding: 0.6rem 0.75rem 0.75rem;
		margin: 0;
		min-width: 0;
	}
	legend {
		font-size: 0.85rem;
		font-weight: 600;
		padding: 0 0.25rem;
	}
	.grid {
		grid-template-columns: repeat(auto-fit, minmax(min(100%, 170px), 1fr));
	}
</style>
