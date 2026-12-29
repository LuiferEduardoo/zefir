<script lang="ts">
	import { ApiError } from '#lib/api/client.ts';
	import type { CreatedEnrollToken, EnrollToken, NodeInfo } from '#lib/api/types.ts';
	import Button from '#lib/components/atoms/Button.svelte';
	import AsyncState from '#lib/components/molecules/AsyncState.svelte';
	import Notice from '#lib/components/molecules/Notice.svelte';
	import PageHeader from '#lib/components/molecules/PageHeader.svelte';
	import Section from '#lib/components/molecules/Section.svelte';
	import EnrollDialog from '#lib/components/organisms/EnrollDialog.svelte';
	import EnrollTokenList from '#lib/components/organisms/EnrollTokenList.svelte';
	import FleetTable from '#lib/components/organisms/FleetTable.svelte';
	import { t } from '#lib/i18n/i18n.svelte.ts';
	import { emptyEnrollDraft, enrollBody, tokenMetadata } from '#lib/enroll.ts';
	import { MINUTE } from '#lib/metrics.ts';
	import { activeNodes, applyLiveness, hostUsage, lastUsage, type HostUsage } from '#lib/nodes.ts';
	import { poll } from '#lib/poll.ts';
	import { Action } from '#lib/stores/action.svelte.ts';
	import { clock } from '#lib/stores/clock.svelte.ts';
	import { live } from '#lib/stores/live.svelte.ts';
	import { api, session } from '#lib/stores/session.svelte.ts';
	import { toasts } from '#lib/stores/toasts.svelte.ts';
	import { onMount } from 'svelte';

	let nodes = $state<NodeInfo[]>([]);
	let usage = $state<Record<string, HostUsage>>({});
	let loading = $state(true);
	let loadError = $state<unknown>(null);

	/** Enrolling nodes, and even listing the tokens, needs an administrator. */
	const admin = $derived(session.can('admin'));
	let tokens = $state<EnrollToken[]>([]);
	/**
	 * Why tokens cannot be listed: `403` without admin, `503` without `[grpc]`
	 * (translated in the markup), or another error's message.
	 */
	let tokensError = $state<{ status: 403 | 503 } | { message: string } | null>(null);
	const tokenAction = new Action();

	let enrolling = $state(false);
	let draft = $state(emptyEnrollDraft());
	let errors = $state<Record<string, string>>({});
	// The token is a secret: it lives in this page's state only, never in a
	// store or browser storage, and is dropped when the dialog closes.
	let created = $state<CreatedEnrollToken | null>(null);
	const enroll = new Action();

	async function loadNodes() {
		try {
			nodes = await api.nodes.list();
			loadError = null;
		} catch (e) {
			loadError = e;
		} finally {
			loading = false;
		}
	}

	/** Seeds each reachable node's usage with its latest sample; live events keep it current. */
	async function loadUsage() {
		const to = Date.now();
		await Promise.all(
			activeNodes(nodes)
				.filter((n) => n.connected && !usage[n.name])
				.map(async (n) => {
					const series = await api.nodes.metrics(n.name, { from: to - 5 * MINUTE, to, resolution: 'raw' }).catch(() => null);
					const latest = lastUsage(series);
					if (latest && !usage[n.name]) usage = { ...usage, [n.name]: latest };
				})
		);
	}

	async function loadTokens() {
		try {
			tokens = await api.nodes.enrollTokens();
			tokensError = null;
		} catch (e) {
			tokensError =
				e instanceof ApiError && (e.status === 403 || e.status === 503)
					? { status: e.status }
					: { message: e instanceof Error ? e.message : String(e) };
		}
	}

	onMount(() => {
		void loadNodes().then(loadUsage);
		if (admin) void loadTokens();
		const stopPoll = poll(async () => {
			await loadNodes();
			await loadUsage();
		}, 15_000);
		const unsubscribe = live.subscribe((event) => {
			if (event.type === 'node_liveness') nodes = applyLiveness(nodes, event.data);
			else if (event.type === 'metrics' && event.data.host)
				usage = { ...usage, [event.data.node]: hostUsage(event.data.at, event.data.host) };
		});
		return () => {
			stopPoll();
			unsubscribe();
		};
	});

	function openEnroll() {
		draft = emptyEnrollDraft();
		errors = {};
		created = null;
		enroll.reset();
		enrolling = true;
	}

	function closeEnroll() {
		enrolling = false;
		created = null;
		draft = emptyEnrollDraft();
	}

	async function createToken() {
		const result = enrollBody(draft);
		errors = result.errors;
		if (!result.body) return;
		const body = result.body;
		const token = await enroll.run(() => api.nodes.createEnrollToken(body));
		if (token) {
			created = token;
			tokens = [tokenMetadata(token), ...tokens];
		}
	}

	async function deleteToken(token: EnrollToken) {
		const ok = await tokenAction.run(async () => {
			await api.nodes.deleteEnrollToken(token.id);
			return true;
		});
		if (ok) {
			tokens = tokens.filter((t) => t.id !== token.id);
			toasts.push(t('ops.fleet.tokenDeleted'));
		}
	}

	const online = $derived(nodes.filter((n) => n.connected).length);
	const active = $derived(activeNodes(nodes).length);

	function tokensErrorText(error: NonNullable<typeof tokensError>): string {
		if ('message' in error) return error.message;
		return error.status === 403 ? t('ops.fleet.tokensForbidden') : t('ops.fleet.tokensNoGrpc');
	}
</script>

<PageHeader
	title={t('nav.fleet')}
	subtitle={loading ? t('ops.fleet.subtitleLoading') : t('ops.fleet.subtitle', { online, active })}
>
	{#snippet actions()}
		{#if admin}<Button variant="primary" onclick={openEnroll}>{t('ops.fleet.enrollNode')}</Button>{/if}
	{/snippet}
</PageHeader>

<AsyncState {loading} error={loadError}>
	<Section title={t('ops.nodes')}>
		<FleetTable {nodes} {usage} now={clock.now} />
	</Section>
</AsyncState>

{#if admin}
	<Section title={t('ops.fleet.enrollmentTokens')}>
		{#if tokensError}
			<Notice>{tokensErrorText(tokensError)}</Notice>
		{:else}
			{#if tokenAction.error}<Notice tone="danger">{tokenAction.error}</Notice>{/if}
			<EnrollTokenList {tokens} now={clock.now} busy={tokenAction.busy} onDelete={deleteToken} />
		{/if}
	</Section>

	<EnrollDialog
		open={enrolling}
		bind:draft
		{errors}
		busy={enroll.busy}
		error={enroll.error}
		{created}
		onSubmit={createToken}
		onClose={closeEnroll}
	/>
{/if}
