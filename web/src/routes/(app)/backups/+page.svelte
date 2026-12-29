<script lang="ts">
	import { BackupHistory } from '#lib/backup-history.svelte.ts';
	import AsyncState from '#lib/components/molecules/AsyncState.svelte';
	import Notice from '#lib/components/molecules/Notice.svelte';
	import PageHeader from '#lib/components/molecules/PageHeader.svelte';
	import BackupTable from '#lib/components/organisms/BackupTable.svelte';
	import RestoreDialog from '#lib/components/organisms/RestoreDialog.svelte';
	import { t } from '#lib/i18n/i18n.svelte.ts';
	import { poll } from '#lib/poll.ts';
	import { live } from '#lib/stores/live.svelte.ts';
	import { api, session } from '#lib/stores/session.svelte.ts';
	import { toasts } from '#lib/stores/toasts.svelte.ts';
	import { onMount } from 'svelte';

	const history = new BackupHistory(api.backups, (message) => toasts.push(message));
	const admin = $derived(session.can('admin'));

	// Live events may be missed: ask while something is running.
	$effect(() => {
		if (history.active) return poll(() => history.load(), 3000);
	});

	onMount(() => {
		void history.load();
		return live.subscribe((event) => history.onEvent(event));
	});
</script>

<PageHeader title={t('nav.backups')} subtitle={t('backups.subtitle')} />

<AsyncState loading={history.loading} error={history.error}>
	{#if history.remove.error}<Notice tone="danger">{history.remove.error}</Notice>{/if}
	<BackupTable
		backups={history.backups}
		showService
		empty={t('backups.emptyHint')}
		busy={history.remove.busy}
		onRestore={admin ? (b) => history.open(b) : undefined}
		onDelete={admin ? (b) => history.delete(b) : undefined}
		onForget={admin ? (b) => history.forget(b) : undefined}
	/>
</AsyncState>

{#if history.restoring}
	<RestoreDialog
		backup={history.restoring}
		busy={history.restore.busy}
		error={history.restore.error}
		onRestore={(body) => history.startRestore(body)}
		onClose={() => (history.restoring = null)}
	/>
{/if}
