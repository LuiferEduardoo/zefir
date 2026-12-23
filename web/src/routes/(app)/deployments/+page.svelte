<script lang="ts">
	import type { Deployment } from '#lib/api/types.ts';
	import AsyncState from '#lib/components/molecules/AsyncState.svelte';
	import PageHeader from '#lib/components/molecules/PageHeader.svelte';
	import DeploymentTable from '#lib/components/organisms/DeploymentTable.svelte';
	import { isTerminal } from '#lib/deployments.ts';
	import { t } from '#lib/i18n/i18n.svelte.ts';
	import { poll } from '#lib/poll.ts';
	import { api } from '#lib/stores/session.svelte.ts';
	import { onMount } from 'svelte';

	let deployments = $state<Deployment[]>([]);
	let loading = $state(true);
	let loadError = $state<unknown>(null);

	async function load() {
		try {
			deployments = await api.deployments.list(50);
			loadError = null;
		} catch (e) {
			loadError = e;
		} finally {
			loading = false;
		}
	}

	onMount(() => {
		void load();
		// Refresh faster while something is deploying.
		return poll(async () => {
			await load();
		}, 5000);
	});

	const active = $derived(deployments.filter((d) => !isTerminal(d.status)).length);
</script>

<PageHeader
	title={t('nav.deployments')}
	subtitle={active ? t('workloads.inProgress', { count: active }) : t('workloads.deploymentsSubtitle')}
/>

<AsyncState {loading} error={loadError}>
	<DeploymentTable {deployments} showService empty={t('workloads.noDeploymentsHint')} />
</AsyncState>
