<script lang="ts">
	import { t } from '../../i18n/i18n.svelte.ts';
	import Button from '../atoms/Button.svelte';

	interface Props {
		/** The text shown and copied (a URL, a generated secret…). */
		value: string;
		/** Accessible name of the copy button's target, e.g. the secret's name. */
		label?: string;
	}

	let { value, label }: Props = $props();

	let copied = $state(false);

	async function copy() {
		try {
			await navigator.clipboard.writeText(value);
			copied = true;
		} catch {
			copied = false;
		}
	}
</script>

<div class="copy">
	<code class="value break">{value}</code>
	<Button size="sm" onclick={copy} aria-label={label ? `${t('common.copy')} ${label}` : undefined}
		>{copied ? t('common.copied') : t('common.copy')}</Button
	>
</div>

<style>
	.copy {
		display: flex;
		align-items: flex-start;
		gap: 0.5rem;
		min-width: 0;
	}
	.value {
		flex: 1 1 auto;
		min-width: 0;
		display: block;
		padding: 0.35rem 0.5rem;
		background: var(--surface);
		border: 1px solid var(--border);
		border-radius: var(--radius-sm);
		user-select: all;
	}
</style>
