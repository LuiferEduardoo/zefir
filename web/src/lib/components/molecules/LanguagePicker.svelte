<script lang="ts">
	// The dashboard language selector (English / Español).
	import { LOCALES, t, type Locale } from '../../i18n/i18n.svelte.ts';

	interface Props {
		value: Locale;
		onChange: (locale: Locale) => void;
		/** Show the hint under the selector. */
		hint?: boolean;
	}

	let { value, onChange, hint = true }: Props = $props();
	const uid = $props.id();
</script>

<div class="field">
	<label for="language-{uid}">{t('language.label')}</label>
	<select
		id="language-{uid}"
		{value}
		onchange={(e) => onChange((e.currentTarget as HTMLSelectElement).value as Locale)}
	>
		{#each LOCALES as locale (locale)}
			<!-- Each language is named in itself, so it can be found in any language. -->
			<option value={locale} lang={locale}>{t(`language.${locale}`)}</option>
		{/each}
	</select>
	{#if hint}<span class="help">{t('language.hint')}</span>{/if}
</div>

<style>
	.field {
		display: flex;
		flex-direction: column;
		gap: 0.3rem;
		min-width: 0;
		max-width: 20rem;
	}
	label {
		font-size: 0.85rem;
		font-weight: 600;
	}
	.help {
		font-size: 0.8rem;
		color: var(--text-muted);
	}
</style>
