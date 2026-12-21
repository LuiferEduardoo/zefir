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
	import { activity } from '#lib/stores/activity.svelte.ts';
	import { live } from '#lib/stores/live.svelte.ts';
	import { api } from '#lib/stores/session.svelte.ts';
	import { onMount } from 'svelte';

	const UNAVAILABLE = 'Monitoring is disabled or no agent is attached to this Control Plane.';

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
			[nodes] = await Promise.all([api.monitoring.nodes(), loadHealth(), loadAlerts()]);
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
			else if (event.type === 'node_liveness') {
				const { node, status, at } = event.data;
				const known = nodes.some((n) => n.name === node);
				nodes = known
					? nodes.map((n) => (n.name === node ? { ...n, status, last_seen: at } : n))
					: [...nodes, { name: node, status, last_seen: at }];
			}
		});
	});

	const unhealthy = $derived(health.filter((h) => h.state === 'unhealthy').length);
</script>

<PageHeader title="Overview" subtitle="Nodes, service health, open alerts and live activity." />

<AsyncState {loading} error={monitoringError} unavailable={UNAVAILABLE}>
	<div class="grid">
		<Section title="Nodes"><NodeList {nodes} /></Section>
		<Section title="Open alerts ({alerts.length})">
			<AlertList {alerts} empty="Nothing is firing." />
		</Section>
	</div>
	<Section title="Service health{unhealthy ? ` · ${unhealthy} unhealthy` : ''}">
		<HealthTable {health} />
	</Section>
</AsyncState>

<Section title="Recent deployments">
	{#snippet actions()}<a class="small" href="/deployments">All deployments</a>{/snippet}
	<AsyncState loading={false} error={deploymentsError}>
		<DeploymentTable {deployments} showService />
	</AsyncState>
</Section>

<Section title="Live activity">
	<ActivityFeed items={activity.items} />
</Section>
