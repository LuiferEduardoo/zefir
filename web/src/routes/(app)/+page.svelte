<script lang="ts">
	import type { Alert, Deployment, NodeInfo, ServiceHealth } from '#lib/api/types.ts';
	import DeploymentTable from '#lib/components/organisms/DeploymentTable.svelte';
	import PageHeader from '#lib/components/molecules/PageHeader.svelte';
	import Section from '#lib/components/molecules/Section.svelte';
	import AsyncState from '#lib/components/molecules/AsyncState.svelte';
	import ActivityFeed from '#lib/components/organisms/ActivityFeed.svelte';
	import AlertList from '#lib/components/organisms/AlertList.svelte';
	import HealthTable from '#lib/components/organisms/HealthTable.svelte';
	import NodeList from '#lib/components/organisms/NodeList.svelte';
	import { t, tn } from '#lib/i18n/i18n.svelte.ts';
	import { applyLiveness } from '#lib/nodes.ts';
	import { activity } from '#lib/stores/activity.svelte.ts';
	import { live } from '#lib/stores/live.svelte.ts';
	import { api } from '#lib/stores/session.svelte.ts';
	import { onMount } from 'svelte';

	let nodes = $state<NodeInfo[]>([]);
	let health = $state<ServiceHealth[]>([]);
	let alerts = $state<Alert[]>([]);
	let deployments = $state<Deployment[]>([]);
	let deploymentsError = $state<unknown>(null);
	let loading = $state(true);
	let monitoringError = $state<unknown>(null);

	async function loadHealth() {
		health = await api.monitoring.health();
	}

	async function loadAlerts() {
		alerts = await api.monitoring.alerts({ open: true, limit: 20 });
	}

	async function load() {
		try {
			[nodes] = await Promise.all([api.nodes.list(), loadHealth(), loadAlerts()]);
			monitoringError = null;
		} catch (e) {
			monitoringError = e;
		} finally {
			loading = false;
		}
	}

	async function loadDeployments() {
		try {
			deployments = await api.deployments.list(5);
			deploymentsError = null;
		} catch (e) {
			deploymentsError = e;
		}
	}

	onMount(() => {
		void load();
		void loadDeployments();
		return live.subscribe((event) => {
			if (event.type === 'health_changed' || event.type === 'crash_loop' || event.type === 'crash_loop_recovered')
				void loadHealth().catch(() => {});
			else if (event.type === 'alert') void loadAlerts().catch(() => {});
			else if (event.type === 'node_liveness') nodes = applyLiveness(nodes, event.data);
		});
	});

	const unhealthy = $derived(health.filter((h) => h.state === 'unhealthy').length);
</script>

<PageHeader title={t('nav.overview')} subtitle={t('ops.overview.subtitle')} />

<AsyncState {loading} error={monitoringError} unavailable={t('ops.unavailable')}>
	<div class="grid">
		<Section title={t('ops.nodes')}><NodeList {nodes} /></Section>
		<Section title={t('ops.overview.openAlerts', { count: alerts.length })}>
			<AlertList {alerts} empty={t('ops.overview.nothingFiring')} />
		</Section>
	</div>
	<Section title={unhealthy ? tn('ops.overview.unhealthy', unhealthy) : t('ops.serviceHealth')}>
		<HealthTable {health} />
	</Section>
</AsyncState>

<Section title={t('ops.overview.recentDeployments')}>
	{#snippet actions()}<a class="small" href="/deployments">{t('ops.overview.allDeployments')}</a>{/snippet}
	<AsyncState loading={false} error={deploymentsError}>
		<DeploymentTable {deployments} showService />
	</AsyncState>
</Section>

<Section title={t('ops.overview.liveActivity')}>
	<ActivityFeed items={activity.items} />
</Section>
