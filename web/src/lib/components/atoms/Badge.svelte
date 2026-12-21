<script lang="ts">
	import type { Snippet } from 'svelte';

	export type Tone = 'neutral' | 'success' | 'warning' | 'danger' | 'info' | 'accent';

	interface Props {
		tone?: Tone;
		title?: string;
		children: Snippet;
	}

	let { tone = 'neutral', title, children }: Props = $props();
</script>

<span class="badge {tone}" {title}>{@render children()}</span>

<style>
	.badge {
		display: inline-flex;
		align-items: center;
		gap: 0.3rem;
		padding: 0.05rem 0.5rem;
		border-radius: 999px;
		font-size: 0.78rem;
		font-weight: 600;
		white-space: nowrap;
		background: var(--surface-2);
		color: var(--text-muted);
		border: 1px solid var(--border);
	}
	.success {
		background: var(--success-soft);
		color: var(--success);
		border-color: transparent;
	}
	.warning {
		background: var(--warning-soft);
		color: var(--warning);
		border-color: transparent;
	}
	.danger {
		background: var(--danger-soft);
		color: var(--danger);
		border-color: transparent;
	}
	.info {
		background: var(--info-soft);
		color: var(--info);
		border-color: transparent;
	}
	.accent {
		background: var(--accent-soft);
		color: var(--accent);
		border-color: transparent;
	}
</style>
