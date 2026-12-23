<script lang="ts">
	import { t } from '../../i18n/i18n.svelte.ts';
	import type { Toast } from '../../stores/toasts.svelte.ts';

	interface Props {
		items: readonly Toast[];
		onDismiss: (id: number) => void;
	}

	let { items, onDismiss }: Props = $props();
</script>

<div class="toasts" aria-live="polite">
	{#each items as toast (toast.id)}
		<div class="toast {toast.tone}">
			<span class="break">{toast.text}</span>
			<button aria-label={t('common.dismiss')} onclick={() => onDismiss(toast.id)}>×</button>
		</div>
	{/each}
</div>

<style>
	.toasts {
		position: fixed;
		right: 1rem;
		bottom: 1rem;
		display: flex;
		flex-direction: column;
		gap: 0.5rem;
		z-index: 30;
		max-width: min(24rem, calc(100vw - 2rem));
	}
	.toast {
		display: flex;
		align-items: flex-start;
		gap: 0.75rem;
		padding: 0.6rem 0.8rem;
		border-radius: var(--radius-sm);
		background: var(--surface);
		border: 1px solid var(--border);
		border-left: 4px solid var(--info);
		box-shadow: var(--shadow);
	}
	.success {
		border-left-color: var(--success);
	}
	.danger {
		border-left-color: var(--danger);
	}
	button {
		margin-left: auto;
		background: none;
		border: none;
		color: var(--text-muted);
		font-size: 1.1rem;
		line-height: 1;
		cursor: pointer;
	}
</style>
