<script lang="ts">
	import type { Snippet } from 'svelte';

	interface Props {
		tone?: 'info' | 'success' | 'warning' | 'danger';
		title?: string;
		children: Snippet;
	}

	let { tone = 'info', title, children }: Props = $props();
</script>

<div class="notice {tone}" role={tone === 'danger' ? 'alert' : 'status'}>
	{#if title}<strong>{title}</strong>{/if}
	<div>{@render children()}</div>
</div>

<style>
	.notice {
		border-radius: var(--radius-sm);
		padding: 0.6rem 0.8rem;
		border: 1px solid transparent;
		display: flex;
		flex-direction: column;
		gap: 0.15rem;
		overflow-wrap: anywhere;
	}
	.info {
		background: var(--info-soft);
		color: var(--text);
		border-color: color-mix(in srgb, var(--info) 30%, transparent);
	}
	.success {
		background: var(--success-soft);
		border-color: color-mix(in srgb, var(--success) 30%, transparent);
	}
	.warning {
		background: var(--warning-soft);
		border-color: color-mix(in srgb, var(--warning) 30%, transparent);
	}
	.danger {
		background: var(--danger-soft);
		border-color: color-mix(in srgb, var(--danger) 35%, transparent);
	}
</style>
