<script lang="ts">
	import { parseArgv } from '../../argv.ts';
	import { t, tn } from '../../i18n/i18n.svelte.ts';
	import Field from './Field.svelte';

	// An argv text box (`migrate_cmd`, `command`) with a preview of the
	// arguments the server will receive, one chip each, so that
	// `npm run migrate` visibly becomes three arguments.

	interface Props {
		label: string;
		id: string;
		value: string;
		hint?: string;
		error?: string | null;
		placeholder?: string;
	}

	let { label, id, value = $bindable(), hint, error, placeholder }: Props = $props();

	const parsed = $derived(parseArgv(value));
</script>

<Field {label} for={id} {hint} {error}>
	<textarea {id} class="mono" rows="2" spellcheck="false" {placeholder} bind:value></textarea>
	{#if parsed.argv.length && !parsed.error}
		<div class="preview" aria-live="polite">
			<span class="small muted">{tn('workloads.argvCount', parsed.argv.length)}</span>
			<ol class="chips" aria-label={t('workloads.argvPreview')}>
				{#each parsed.argv as arg, i (i)}
					<li class={["chip mono", { program: i === 0 }]}>{arg === '' ? '""' : arg}</li>
				{/each}
			</ol>
		</div>
	{/if}
</Field>

<style>
	.preview {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 0.4rem;
	}
	.chips {
		display: flex;
		flex-wrap: wrap;
		gap: 0.3rem;
		list-style: none;
		margin: 0;
		padding: 0;
	}
	.chip {
		padding: 0.05rem 0.45rem;
		border-radius: var(--radius-sm);
		border: 1px solid var(--border);
		background: var(--surface-2);
		font-size: 0.78rem;
		white-space: pre;
		max-width: 100%;
		overflow: hidden;
		text-overflow: ellipsis;
	}
	.program {
		border-color: var(--accent);
	}
	.small {
		font-size: 0.78rem;
	}
	.muted {
		color: var(--text-muted);
	}
</style>
