<script lang="ts">
	import { t } from '../../i18n/i18n.svelte.ts';
	interface Props {
		label?: string;
	}

	let { label }: Props = $props();
</script>

<span class="wrap" role="status">
	<span class="spinner" aria-hidden="true"></span>
	<span class="muted small">{label ?? t('common.loading')}</span>
</span>

<style>
	.wrap {
		display: inline-flex;
		align-items: center;
		gap: 0.5rem;
	}
	.spinner {
		width: 1rem;
		height: 1rem;
		border: 2px solid var(--border);
		border-top-color: var(--accent);
		border-radius: 50%;
		animation: spin 0.8s linear infinite;
	}
	@keyframes spin {
		to {
			transform: rotate(360deg);
		}
	}
</style>
