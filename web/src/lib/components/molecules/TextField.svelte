<script lang="ts">
	import type { Snippet } from 'svelte';
	import type { HTMLInputAttributes } from 'svelte/elements';

	interface Props extends Omit<HTMLInputAttributes, 'value'> {
		label: string;
		value: string;
		hint?: string;
		error?: string | null;
		/** A small button at the end of the input, inside it. */
		trailing?: Snippet;
	}

	let { label, value = $bindable(''), hint, error, trailing, id, ...rest }: Props = $props();

	const uid = $props.id();
	const inputId = $derived(id ?? `field-${uid}`);
</script>

<div class="field">
	<label for={inputId}>{label}</label>
	<div class={['control', { 'has-trailing': trailing }]}>
		<input
			{...rest}
			id={inputId}
			bind:value
			aria-invalid={error ? true : undefined}
			aria-describedby={hint || error ? `${inputId}-help` : undefined}
		/>
		{@render trailing?.()}
	</div>
	{#if error}
		<span id="{inputId}-help" class="help error">{error}</span>
	{:else if hint}
		<span id="{inputId}-help" class="help">{hint}</span>
	{/if}
</div>

<style>
	.field {
		display: flex;
		flex-direction: column;
		gap: 0.3rem;
		min-width: 0;
	}
	.control {
		position: relative;
	}
	.has-trailing input {
		padding-right: 2.6rem;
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
	input[aria-invalid='true'] {
		border-color: var(--danger);
	}
</style>
