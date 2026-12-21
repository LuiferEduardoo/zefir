<script lang="ts">
	interface Props {
		tone: 'success' | 'warning' | 'danger' | 'neutral';
		label: string;
		pulse?: boolean;
	}

	let { tone, label, pulse = false }: Props = $props();
</script>

<span class={["dot", tone, { pulse }]} role="img" aria-label={label} title={label}></span>

<style>
	.dot {
		display: inline-block;
		width: 0.6rem;
		height: 0.6rem;
		border-radius: 50%;
		background: var(--text-muted);
		flex: none;
	}
	.success {
		background: var(--success);
	}
	.warning {
		background: var(--warning);
	}
	.danger {
		background: var(--danger);
	}
	.pulse {
		animation: pulse 1.4s ease-in-out infinite;
	}
	@keyframes pulse {
		50% {
			opacity: 0.35;
		}
	}
	@media (prefers-reduced-motion: reduce) {
		.pulse {
			animation: none;
		}
	}
</style>
