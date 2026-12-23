<script lang="ts">
	import type { ServiceConnection } from '../../api/types.ts';
	import { t } from '../../i18n/i18n.svelte.ts';
	import CopyValue from '../molecules/CopyValue.svelte';

	interface Props {
		connection: ServiceConnection;
	}

	let { connection }: Props = $props();
</script>

<div class="stack card-body">
	<div class="stack url">
		<span class="label">{t('catalog.connectionUrl')}</span>
		<CopyValue value={connection.url} label={t('catalog.connectionUrl')} />
		<span class="small muted">{t('catalog.connectionUrlHint')}</span>
	</div>
	<dl class="small">
		<dt>{t('catalog.hostPort')}</dt>
		<dd class="mono break">{connection.host}:{connection.port}</dd>
		{#if connection.username}
			<dt>{t('catalog.user')}</dt>
			<dd class="mono break">{connection.username}</dd>
		{/if}
		{#if connection.database}
			<dt>{t('catalog.databaseName')}</dt>
			<dd class="mono break">{connection.database}</dd>
		{/if}
		{#if connection.password_secret}
			<dt>{t('catalog.passwordSecret')}</dt>
			<dd>{t('catalog.passwordSecretValue', { key: connection.password_secret })}</dd>
		{/if}
	</dl>
	{#if connection.url_secret}
		<p class="small muted">{t('catalog.urlSecretNote', { key: connection.url_secret })}</p>
	{/if}
</div>

<style>
	.card-body {
		gap: 0.75rem;
	}
	.url {
		gap: 0.3rem;
	}
	.label {
		font-size: 0.85rem;
		font-weight: 600;
	}
	dl {
		display: grid;
		grid-template-columns: max-content minmax(0, 1fr);
		gap: 0.35rem 1rem;
		margin: 0;
	}
	dt {
		font-weight: 600;
		color: var(--text-muted);
	}
	dd {
		margin: 0;
	}
</style>
