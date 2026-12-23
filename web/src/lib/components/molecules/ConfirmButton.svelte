<script lang="ts">
	import { t } from '../../i18n/i18n.svelte.ts';
	import type { Snippet } from 'svelte';
	import Button from '../atoms/Button.svelte';

	interface Props {
		/** Question shown before confirming, e.g. "Delete project shop?". */
		question: string;
		confirmLabel?: string;
		variant?: 'danger' | 'secondary' | 'primary';
		size?: 'sm' | 'md';
		busy?: boolean;
		disabled?: boolean;
		onConfirm: () => void;
		children: Snippet;
	}

	let {
		question,
		confirmLabel,
		variant = 'danger',
		size = 'md',
		busy = false,
		disabled = false,
		onConfirm,
		children
	}: Props = $props();

	let asking = $state(false);
</script>

{#if asking}
	<span class="confirm" role="group" aria-label={question}>
		<span class="small">{question}</span>
		<Button
			{variant}
			{size}
			{busy}
			onclick={() => {
				asking = false;
				onConfirm();
			}}>{confirmLabel ?? t('common.confirm')}</Button
		>
		<Button {size} variant="ghost" onclick={() => (asking = false)}>{t('common.cancel')}</Button>
	</span>
{:else}
	<Button {variant} {size} {busy} {disabled} onclick={() => (asking = true)}>{@render children()}</Button>
{/if}

<style>
	.confirm {
		display: inline-flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 0.4rem;
	}
</style>
