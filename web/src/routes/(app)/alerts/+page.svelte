<script lang="ts">
	import type { Alert, AlertChannel, AlertChannelCreate, ChannelConfig, Severity } from '#lib/api/types.ts';
	import Button from '#lib/components/atoms/Button.svelte';
	import AsyncState from '#lib/components/molecules/AsyncState.svelte';
	import Notice from '#lib/components/molecules/Notice.svelte';
	import PageHeader from '#lib/components/molecules/PageHeader.svelte';
	import Section from '#lib/components/molecules/Section.svelte';
	import AlertList from '#lib/components/organisms/AlertList.svelte';
	import ChannelCreateForm from '#lib/components/organisms/ChannelCreateForm.svelte';
	import ChannelList from '#lib/components/organisms/ChannelList.svelte';
	import { Action } from '#lib/stores/action.svelte.ts';
	import { live } from '#lib/stores/live.svelte.ts';
	import { api } from '#lib/stores/session.svelte.ts';
	import { toasts } from '#lib/stores/toasts.svelte.ts';
	import { errorMessage } from '#lib/api/client.ts';
	import { onMount } from 'svelte';

	const PAGE = 50;

	let alerts = $state<Alert[]>([]);
	let openOnly = $state(false);
	let hasMore = $state(false);
	let loading = $state(true);
	let loadError = $state<unknown>(null);
	const more = new Action();

	let channels = $state<AlertChannel[]>([]);
	let channelsLoading = $state(true);
	let channelsError = $state<unknown>(null);
	let busyId = $state<string | null>(null);
	let channelError = $state<string | null>(null);
	const create = new Action();

	async function loadAlerts() {
		loading = true;
		try {
			const page = await api.monitoring.alerts({ limit: PAGE, open: openOnly });
			alerts = page;
			hasMore = page.length === PAGE;
			loadError = null;
		} catch (e) {
			loadError = e;
		} finally {
			loading = false;
		}
	}

	async function loadMore() {
		const last = alerts[alerts.length - 1];
		if (!last) return;
		const page = await more.run(() => api.monitoring.alerts({ limit: PAGE, before: last.created_at, open: openOnly }));
		if (page) {
			const known = new Set(alerts.map((a) => a.id));
			alerts = [...alerts, ...page.filter((a) => !known.has(a.id))];
			hasMore = page.length === PAGE;
		}
	}

	async function loadChannels() {
		try {
			channels = await api.channels.list();
			channelsError = null;
		} catch (e) {
			channelsError = e;
		} finally {
			channelsLoading = false;
		}
	}

	onMount(() => {
		void loadAlerts();
		void loadChannels();
		return live.subscribe((event) => {
			if (event.type === 'alert') void loadAlerts();
		});
	});

	async function channelAction<T>(channel: AlertChannel, fn: () => Promise<T>): Promise<T | undefined> {
		busyId = channel.id;
		channelError = null;
		try {
			return await fn();
		} catch (e) {
			channelError = `${channel.name}: ${errorMessage(e)}`;
			return undefined;
		} finally {
			busyId = null;
		}
	}

	const replaceChannel = (updated: AlertChannel) =>
		(channels = channels.map((c) => (c.id === updated.id ? updated : c)));

	async function toggle(channel: AlertChannel) {
		const updated = await channelAction(channel, () => api.channels.update(channel.id, { enabled: !channel.enabled }));
		if (updated) replaceChannel(updated);
	}

	async function severity(channel: AlertChannel, min_severity: Severity) {
		const updated = await channelAction(channel, () => api.channels.update(channel.id, { min_severity }));
		if (updated) replaceChannel(updated);
	}

	async function replaceConfig(channel: AlertChannel, config: ChannelConfig): Promise<boolean> {
		const updated = await channelAction(channel, () => api.channels.update(channel.id, { config }));
		if (!updated) return false;
		replaceChannel(updated);
		toasts.push(`${channel.name}: credentials replaced.`);
		return true;
	}

	async function test(channel: AlertChannel) {
		const ok = await channelAction(channel, async () => {
			await api.channels.test(channel.id);
			return true;
		});
		if (ok) toasts.push(`${channel.name}: test notification delivered.`);
	}

	async function remove(channel: AlertChannel) {
		const ok = await channelAction(channel, async () => {
			await api.channels.remove(channel.id);
			return true;
		});
		if (ok) channels = channels.filter((c) => c.id !== channel.id);
	}

	async function createChannel(body: AlertChannelCreate): Promise<boolean> {
		const channel = await create.run(() => api.channels.create(body));
		if (!channel) return false;
		channels = [...channels, channel].sort((a, b) => a.name.localeCompare(b.name));
		toasts.push(`Channel ${channel.name} added. Send a test to check it.`);
		return true;
	}
</script>

<PageHeader title="Alerts" subtitle="Alert history and where notifications are delivered." />

<Section title="History">
	{#snippet actions()}
		<label class="row small">
			<input type="checkbox" bind:checked={openOnly} onchange={() => loadAlerts()} />
			Firing only
		</label>
	{/snippet}
	<AsyncState
		loading={loading && alerts.length === 0}
		error={loadError}
		unavailable="Monitoring is disabled or no agent is attached to this Control Plane."
	>
		<AlertList {alerts} empty={openOnly ? 'Nothing is firing.' : 'No alerts yet.'} />
		{#if hasMore}
			<div><Button busy={more.busy} onclick={loadMore}>Load older alerts</Button></div>
		{/if}
		{#if more.error}<Notice tone="danger">{more.error}</Notice>{/if}
	</AsyncState>
</Section>

<Section title="Notification channels">
	<AsyncState loading={channelsLoading} error={channelsError}>
		{#if channelError}<Notice tone="danger">{channelError}</Notice>{/if}
		<ChannelList
			{channels}
			{busyId}
			onToggle={toggle}
			onSeverity={severity}
			onReplaceConfig={replaceConfig}
			onTest={test}
			onDelete={remove}
		/>
	</AsyncState>
</Section>

<Section title="New channel">
	<ChannelCreateForm busy={create.busy} error={create.error} onCreate={createChannel} />
</Section>
