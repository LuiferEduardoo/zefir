<script lang="ts">
	import { t } from '../../i18n/i18n.svelte.ts';
	import Button from '../atoms/Button.svelte';
	import Notice from './Notice.svelte';

	interface Props {
		label: string;
		value: string;
		onDone: () => void;
	}

	let { label, value, onDone }: Props = $props();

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

<Notice tone="warning" title={label}>
	<div class="stack once">
		<p class="small">{t('shell.secretOnceHelp')}</p>
		<code class="value break">{value}</code>
		<div class="row">
			<Button size="sm" onclick={copy}>{copied ? t('common.copied') : t('common.copy')}</Button>
			<Button size="sm" variant="ghost" onclick={onDone}>{t('shell.secretOnceDone')}</Button>
		</div>
	</div>
</Notice>

<style>
	.once {
		gap: 0.5rem;
		margin-top: 0.25rem;
	}
	.value {
		display: block;
		padding: 0.5rem;
		background: var(--surface);
		border: 1px solid var(--border);
		border-radius: var(--radius-sm);
		user-select: all;
	}
</style>
