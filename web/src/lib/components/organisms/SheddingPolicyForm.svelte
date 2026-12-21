<script lang="ts">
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
		onSave: () => void;
		onReset: () => void;
	}

	let { draft = $bindable(), errors, source, busy, error, onSave, onReset }: Props = $props();

	const groups = [
		{ key: 'expendable', title: 'Stop expendable services (tier 3) when', verb: 'above' },
		{ key: 'normal', title: 'Also stop normal services (tier 2) when', verb: 'above' },
		{ key: 'recovery', title: 'Restore services when', verb: 'below' }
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
		<input type="checkbox" bind:checked={draft.enabled} />
		Enabled (when disabled, shedding only measures and never stops services)
	</label>
	{#each groups as group (group.key)}
		<fieldset>
			<legend>{group.title}</legend>
			<div class="grid">
				<TextField
					label="Memory {group.verb} (%)"
					inputmode="decimal"
					error={errors[`${group.key}.memory`]}
					bind:value={draft[group.key].memory}
				/>
				<TextField
					label="CPU {group.verb} (%)"
					inputmode="decimal"
					hint={group.key === 'recovery' ? undefined : '100 disables the CPU trigger.'}
					error={errors[`${group.key}.cpu`]}
					bind:value={draft[group.key].cpu}
				/>
				<TextField
					label="For at least (s)"
					inputmode="numeric"
					error={errors[`${group.key}.sustain`]}
					bind:value={draft[group.key].sustain}
				/>
			</div>
		</fieldset>
	{/each}
	<div class="grid">
		<TextField
			label="Cooldown (s)"
			inputmode="numeric"
			hint="Minimum time between two state changes."
			error={errors.cooldown}
			bind:value={draft.cooldown}
		/>
		<TextField
			label="Stagger (s)"
			inputmode="numeric"
			hint="Minimum time between two restores."
			error={errors.stagger}
			bind:value={draft.stagger}
		/>
	</div>
	{#if error}<Notice tone="danger">{error}</Notice>{/if}
	<div class="row">
		<Button type="submit" variant="primary" {busy}>Save policy</Button>
		{#if source === 'api'}
			<Button {busy} onclick={onReset}>Revert to the configuration file</Button>
		{/if}
	</div>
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
