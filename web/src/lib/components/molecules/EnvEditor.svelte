<script lang="ts">
	import type { EnvRow } from '../../service-form.ts';
	import Button from '../atoms/Button.svelte';

	interface Props {
		rows: EnvRow[];
		errorFor?: (i: number) => string | undefined;
	}

	let { rows = $bindable(), errorFor = () => undefined }: Props = $props();
</script>

<fieldset>
	<legend>Environment variables</legend>
	<p class="help">
		Values are write-only: existing variables show no value. Leave one blank to keep its current value, or type a new
		one to replace it. Use secrets for credentials.
	</p>
	{#each rows as row, i (i)}
		<div class="item">
			<input
				aria-label="Variable name {i + 1}"
				placeholder="NAME"
				class="mono"
				spellcheck={false}
				bind:value={row.key}
				readonly={row.existing}
			/>
			<input
				aria-label="Value of {row.key || `variable ${i + 1}`}"
				placeholder={row.existing ? '(unchanged)' : 'value'}
				spellcheck={false}
				autocomplete="off"
				bind:value={row.value}
			/>
			<Button size="sm" variant="ghost" aria-label="Remove {row.key || 'variable'}" onclick={() => rows.splice(i, 1)}>
				Remove
			</Button>
		</div>
		{#if errorFor(i)}<span class="help error">{errorFor(i)}</span>{/if}
	{/each}
	<div><Button size="sm" onclick={() => rows.push({ key: '', value: '', existing: false })}>Add variable</Button></div>
</fieldset>

<style>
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
	.item {
		display: grid;
		grid-template-columns: minmax(0, 2fr) minmax(0, 3fr) auto;
		gap: 0.4rem;
	}
	input[readonly] {
		background: var(--surface-2);
	}
	.help {
		font-size: 0.8rem;
		color: var(--text-muted);
	}
	.error {
		color: var(--danger);
	}
	@media (max-width: 560px) {
		.item {
			grid-template-columns: minmax(0, 1fr) auto;
		}
		.item input:nth-child(2) {
			grid-column: 1 / -1;
			grid-row: 2;
		}
	}
</style>
