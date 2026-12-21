<script lang="ts">
	import AsyncState from '#lib/components/molecules/AsyncState.svelte';
	import PageHeader from '#lib/components/molecules/PageHeader.svelte';
	import MetricsGrid from '#lib/components/organisms/MetricsGrid.svelte';
	import { hostCharts } from '#lib/metric-charts.ts';
	import { MetricsLoader } from '#lib/metrics-loader.svelte.ts';
	import { live } from '#lib/stores/live.svelte.ts';
	import { api } from '#lib/stores/session.svelte.ts';
	import { onMount } from 'svelte';

	const loader = new MetricsLoader((query) => api.monitoring.hostMetrics(query));
	const charts = $derived(hostCharts(loader.series));

	onMount(() => {
		void loader.load();
		return live.subscribe((event) => {
			if (event.type === 'metrics' && event.data.host) loader.push(event.data.at, event.data.host);
		});
	});
</script>

<PageHeader title="Metrics" subtitle="CPU, memory, load, network and disk of the node." />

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
