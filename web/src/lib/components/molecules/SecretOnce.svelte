<script lang="ts">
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
		<p class="small">Copy it now: it is shown only once and cannot be retrieved later.</p>
		<code class="value break">{value}</code>
		<div class="row">
			<Button size="sm" onclick={copy}>{copied ? 'Copied' : 'Copy'}</Button>
			<Button size="sm" variant="ghost" onclick={onDone}>I saved it, hide it</Button>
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
