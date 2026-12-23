<script lang="ts">
	import { projectNames } from '#lib/stores/projects.svelte.ts';
	import { page } from '$app/state';
	import AsyncState from '#lib/components/molecules/AsyncState.svelte';
	import PageHeader from '#lib/components/molecules/PageHeader.svelte';
	import MetricsGrid from '#lib/components/organisms/MetricsGrid.svelte';
	import { serviceCharts } from '#lib/metric-charts.ts';
	import { MetricsLoader } from '#lib/metrics-loader.svelte.ts';
	import { live } from '#lib/stores/live.svelte.ts';
	import { api } from '#lib/stores/session.svelte.ts';
	import { onMount, untrack } from 'svelte';

	const projectName = $derived(page.params.project ?? '');
	const serviceName = $derived(page.params.service ?? '');
	const charts = serviceCharts();

	const loader = new MetricsLoader((query) => api.services.metrics(projectName, serviceName, query));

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
	title="Metrics"
	subtitle="Resource usage of the live container of {projectNames.label(projectName)}/{serviceName}."
	breadcrumbs={[
		{ href: '/projects', label: 'Projects' },
		{ href: `/projects/${encodeURIComponent(projectName)}`, label: projectNames.label(projectName) },
		{ href: base, label: serviceName }
	]}
/>

<AsyncState
	loading={loader.loading && !loader.series}
	error={loader.error}
	unavailable="Monitoring is disabled or no agent is attached to this Control Plane."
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
