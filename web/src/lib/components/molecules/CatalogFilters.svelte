<script lang="ts">
	import { categoryLabel } from '../../catalog.ts';
	import { t } from '../../i18n/i18n.svelte.ts';
	import Field from './Field.svelte';

	interface Props {
		/** The search text. */
		query: string;
		/** The chosen category, `''` for all. */
		category: string;
		/** The categories to offer. */
		categories: readonly string[];
	}

	let { query = $bindable(), category = $bindable(), categories }: Props = $props();

	const uid = $props.id();
</script>

<div class="filters">
	<Field label={t('catalog.search')} for="catalog-search-{uid}">
		<input
			id="catalog-search-{uid}"
			type="search"
			spellcheck="false"
			autocomplete="off"
			placeholder={t('catalog.searchPlaceholder')}
			bind:value={query}
		/>
	</Field>
	<Field label={t('catalog.categoryFilter')} for="catalog-category-{uid}">
		<select id="catalog-category-{uid}" bind:value={category}>
			<option value="">{t('catalog.allCategories')}</option>
			{#each categories as c (c)}<option value={c}>{categoryLabel(c)}</option>{/each}
		</select>
	</Field>
</div>

<style>
	.filters {
		display: grid;
		gap: 1rem;
		grid-template-columns: minmax(0, 2fr) minmax(0, 1fr);
	}
	@media (max-width: 600px) {
		.filters {
			grid-template-columns: minmax(0, 1fr);
		}
	}
</style>
