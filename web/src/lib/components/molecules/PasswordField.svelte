<script lang="ts">
	// A password input with an eye button inside it that shows or hides the text.
	import type { HTMLInputAttributes } from 'svelte/elements';
	import { t } from '../../i18n/i18n.svelte.ts';
	import Icon from '../atoms/Icon.svelte';
	import TextField from './TextField.svelte';

	interface Props extends Omit<HTMLInputAttributes, 'value' | 'type'> {
		id: string;
		label: string;
		value: string;
		hint?: string;
		error?: string | null;
		/** Whether the password is readable; set it to false before submitting. */
		revealed?: boolean;
	}

	let { id, value = $bindable(''), revealed = $bindable(false), ...rest }: Props = $props();

	const toggleLabel = $derived(revealed ? t('shell.hidePassword') : t('shell.showPassword'));
</script>

<TextField {...rest} {id} type={revealed ? 'text' : 'password'} bind:value>
	{#snippet trailing()}
		<button
			type="button"
			aria-label={toggleLabel}
			title={toggleLabel}
			aria-controls={id}
			onclick={() => (revealed = !revealed)}
		>
			<Icon name={revealed ? 'eyeOff' : 'eye'} />
		</button>
	{/snippet}
</TextField>

<style>
	button {
		position: absolute;
		inset: 1px 1px 1px auto;
		width: 2.4rem;
		display: flex;
		align-items: center;
		justify-content: center;
		padding: 0;
		border: 0;
		border-radius: var(--radius-sm);
		background: none;
		color: var(--text-muted);
		cursor: pointer;
	}
	button:hover {
		color: var(--text);
	}
	button:focus-visible {
		outline-offset: -2px;
	}
	/* Edge draws its own eye: keep only this one. */
	:global(input[type='password']:has(+ button)::-ms-reveal) {
		display: none;
	}
</style>
