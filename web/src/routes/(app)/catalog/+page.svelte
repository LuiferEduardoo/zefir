<script lang="ts">
	import { page } from '$app/state';
	import type { Template } from '#lib/api/types.ts';
	import AsyncState from '#lib/components/molecules/AsyncState.svelte';
	import CatalogFilters from '#lib/components/molecules/CatalogFilters.svelte';
	import PageHeader from '#lib/components/molecules/PageHeader.svelte';
	import CatalogGrid from '#lib/components/organisms/CatalogGrid.svelte';
	import { categoriesOf, filterTemplates } from '#lib/catalog.ts';
	import { t, tn } from '#lib/i18n/i18n.svelte.ts';
	import { api } from '#lib/stores/session.svelte.ts';
	import { onMount } from 'svelte';

	let templates = $state<Template[]>([]);
	let loading = $state(true);
	let loadError = $state<unknown>(null);
	let query = $state('');
	let category = $state('');

	// `?category=database` (the "Database" path of New service) preselects a category.
	$effect(() => {
		category = page.url.searchParams.get('category') ?? '';
	});

	const categories = $derived(categoriesOf(templates));
	const shown = $derived(filterTemplates(templates, { query, category }));

	onMount(async () => {
		try {
			templates = await api.templates.list();
		} catch (e) {
			loadError = e;
		} finally {
			loading = false;
		}
	});
</script>

<PageHeader
	title={category === 'database' ? t('catalog.databasesTitle') : t('nav.catalog')}
	subtitle={t('catalog.subtitle')}
/>

<AsyncState {loading} error={loadError}>
	<CatalogFilters bind:query bind:category {categories} />
	<p class="small muted">{tn('catalog.templateCount', shown.length)}</p>
	<CatalogGrid templates={shown} />
</AsyncState>
