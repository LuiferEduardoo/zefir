<script lang="ts">
	import type { Snippet } from 'svelte';

	interface Props {
		label: string;
		/** id of the control inside, for the label. */
		for?: string;
		hint?: string;
		error?: string | null;
		children: Snippet;
	}

	let { label, for: htmlFor, hint, error, children }: Props = $props();
</script>

<div class="field">
	<label for={htmlFor}>{label}</label>
	{@render children()}
	{#if error}
		<span class="help error">{error}</span>
	{:else if hint}
		<span class="help">{hint}</span>
	{/if}
</div>

<style>
	.field {
		display: flex;
		flex-direction: column;
		gap: 0.3rem;
		min-width: 0;
	}
	label {
		font-size: 0.85rem;
		font-weight: 600;
	}
	.help {
		font-size: 0.8rem;
		color: var(--text-muted);
	}
	.error {
		color: var(--danger);
	}
</style>
