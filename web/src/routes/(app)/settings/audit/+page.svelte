<script lang="ts">
	import { t } from '#lib/i18n/i18n.svelte.ts';
	import type { AuditEntry } from '#lib/api/types.ts';
	import Button from '#lib/components/atoms/Button.svelte';
	import AsyncState from '#lib/components/molecules/AsyncState.svelte';
	import Notice from '#lib/components/molecules/Notice.svelte';
	import PageHeader from '#lib/components/molecules/PageHeader.svelte';
	import AuditTable from '#lib/components/organisms/AuditTable.svelte';
	import { Action } from '#lib/stores/action.svelte.ts';
	import { api } from '#lib/stores/session.svelte.ts';
	import { onMount } from 'svelte';

	const PAGE = 50;

	let entries = $state<AuditEntry[]>([]);
	let hasMore = $state(false);
	let loading = $state(true);
	let loadError = $state<unknown>(null);
	const more = new Action();

	async function load() {
		loading = true;
		try {
			entries = await api.audit.list({ limit: PAGE });
			hasMore = entries.length === PAGE;
			loadError = null;
		} catch (e) {
			loadError = e;
		} finally {
			loading = false;
		}
	}

	async function loadMore() {
		const last = entries[entries.length - 1];
		if (!last) return;
		const page = await more.run(() => api.audit.list({ limit: PAGE, before: last.id }));
		if (page) {
			entries = [...entries, ...page];
			hasMore = page.length === PAGE;
		}
	}

	onMount(() => void load());
</script>

<PageHeader title={t('nav.audit')} subtitle={t('shell.auditSubtitle')}>
	{#snippet actions()}<Button busy={loading} onclick={load}>{t('shell.refresh')}</Button>{/snippet}
</PageHeader>

<AsyncState loading={loading && entries.length === 0} error={loadError}>
	<AuditTable {entries} />
	{#if hasMore}<div><Button busy={more.busy} onclick={loadMore}>{t('shell.auditLoadMore')}</Button></div>{/if}
	{#if more.error}<Notice tone="danger">{more.error}</Notice>{/if}
</AsyncState>
