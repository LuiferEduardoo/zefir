<script lang="ts">
	import Button from '../atoms/Button.svelte';

	interface Props {
		label: string;
		items: string[];
		placeholder?: string;
		addLabel?: string;
		hint?: string;
		error?: string | null;
		itemErrors?: (i: number) => string | undefined;
	}

	let {
		label,
		items = $bindable(),
		placeholder = '',
		addLabel = 'Add',
		hint,
		error,
		itemErrors = () => undefined
	}: Props = $props();
</script>

<fieldset>
	<legend>{label}</legend>
	{#each items as _, i (i)}
		<div class="item">
			<input aria-label="{label} {i + 1}" {placeholder} bind:value={items[i]} spellcheck={false} />
			<Button size="sm" variant="ghost" aria-label="Remove {items[i] || 'entry'}" onclick={() => items.splice(i, 1)}>
				Remove
			</Button>
		</div>
		{#if itemErrors(i)}<span class="help error">{itemErrors(i)}</span>{/if}
	{/each}
	<div><Button size="sm" onclick={() => items.push('')}>{addLabel}</Button></div>
	{#if error}<span class="help error">{error}</span>{:else if hint}<span class="help">{hint}</span>{/if}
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
		display: flex;
		gap: 0.4rem;
	}
	.help {
		font-size: 0.8rem;
		color: var(--text-muted);
	}
	.error {
		color: var(--danger);
	}
</style>
