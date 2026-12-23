<script lang="ts">
	import { projectNames } from '#lib/stores/projects.svelte.ts';
	import { page } from '$app/state';
	import AsyncState from '#lib/components/molecules/AsyncState.svelte';
	import PageHeader from '#lib/components/molecules/PageHeader.svelte';
	import MetricsGrid from '#lib/components/organisms/MetricsGrid.svelte';
	import { t } from '#lib/i18n/i18n.svelte.ts';
	import { serviceCharts } from '#lib/metric-charts.ts';
	import { MetricsLoader } from '#lib/metrics-loader.svelte.ts';
	import { live } from '#lib/stores/live.svelte.ts';
	import { api } from '#lib/stores/session.svelte.ts';
	import { onMount, untrack } from 'svelte';

	const projectName = $derived(page.params.project ?? '');
	const serviceName = $derived(page.params.service ?? '');
	const loader = new MetricsLoader((query) => api.services.metrics(projectName, serviceName, query));
	const charts = $derived(serviceCharts(loader.series));

	$effect(() => {
		void projectName;
		void serviceName;
		untrack(() => void loader.load());
	});

	onMount(() => {
		return live.subscribe((event) => {
			if (event.type !== 'metrics') return;
			const sample = event.data.services.find(
				(s) => s.service.project === projectName && s.service.name === serviceName
			);
			if (sample) loader.push(event.data.at, sample.values);
		});
	});

	const base = $derived(`/projects/${encodeURIComponent(projectName)}/services/${encodeURIComponent(serviceName)}`);
</script>

<PageHeader
	title={t('workloads.metrics')}
	subtitle={t('workloads.metricsSubtitle', { service: `${projectNames.label(projectName)}/${serviceName}` })}
	breadcrumbs={[
		{ href: '/projects', label: t('nav.projects') },
		{ href: `/projects/${encodeURIComponent(projectName)}`, label: projectNames.label(projectName) },
		{ href: base, label: serviceName }
	]}
/>

<AsyncState
	loading={loader.loading && !loader.series}
	error={loader.error}
	unavailable={t('workloads.monitoringUnavailable')}
>
	<MetricsGrid
		{charts}
		series={loader.series}
		query={loader.query}
		range={loader.range}
		live={loader.live}
		onRange={(range) => loader.load(range)}
	/>
</AsyncState>
