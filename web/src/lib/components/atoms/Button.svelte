<script lang="ts">
	import type { Snippet } from 'svelte';
	import type { HTMLButtonAttributes } from 'svelte/elements';

	interface Props extends HTMLButtonAttributes {
		variant?: 'primary' | 'secondary' | 'danger' | 'ghost';
		size?: 'sm' | 'md';
		busy?: boolean;
		children: Snippet;
	}

	let {
		variant = 'secondary',
		size = 'md',
		busy = false,
		type = 'button',
		disabled,
		children,
		...rest
	}: Props = $props();
</script>

<button
	{...rest}
	{type}
	class="btn {variant} {size}"
	disabled={disabled || busy}
	aria-busy={busy || undefined}
>
	{#if busy}<span class="spinner" aria-hidden="true"></span>{/if}
	{@render children()}
</button>

<style>
	.btn {
		display: inline-flex;
		align-items: center;
		justify-content: center;
		gap: 0.4rem;
		font: inherit;
		font-weight: 550;
		border-radius: var(--radius-sm);
		border: 1px solid var(--border);
		background: var(--surface);
		color: var(--text);
		padding: 0.42rem 0.85rem;
		cursor: pointer;
		white-space: nowrap;
	}
	.btn:hover:not(:disabled) {
		background: var(--surface-2);
	}
	.btn:disabled {
		opacity: 0.55;
		cursor: not-allowed;
	}
	.sm {
		padding: 0.2rem 0.55rem;
		font-size: 0.85rem;
	}
	.primary {
		background: var(--accent);
		border-color: var(--accent);
		color: var(--accent-contrast);
	}
	.primary:hover:not(:disabled) {
		background: var(--accent-hover);
	}
	.danger {
		color: var(--danger);
		border-color: color-mix(in srgb, var(--danger) 45%, var(--border));
	}
	.danger:hover:not(:disabled) {
		background: var(--danger-soft);
	}
	.ghost {
		border-color: transparent;
		background: transparent;
	}
	.spinner {
		width: 0.85em;
		height: 0.85em;
		border: 2px solid currentColor;
		border-right-color: transparent;
		border-radius: 50%;
		animation: spin 0.8s linear infinite;
	}
	@keyframes spin {
		to {
			transform: rotate(360deg);
		}
	}
</style>
