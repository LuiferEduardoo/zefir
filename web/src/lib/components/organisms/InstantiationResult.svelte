<script lang="ts">
	import { servicePath } from '../../api/endpoints.ts';
	import type { Instantiation } from '../../api/types.ts';
	import { progressFinished, progressTone, type ServiceProgress } from '../../catalog.ts';
	import { t, tv } from '../../i18n/i18n.svelte.ts';
	import Badge from '../atoms/Badge.svelte';
	import Button from '../atoms/Button.svelte';
	import Spinner from '../atoms/Spinner.svelte';
	import CopyValue from '../molecules/CopyValue.svelte';
	import Notice from '../molecules/Notice.svelte';

	interface Props {
		result: Instantiation;
		/** Each service's deployment progress, in deploy order. */
		progress: readonly ServiceProgress[];
		/** False once the user hid the generated secrets (they cannot come back). */
		showSecrets: boolean;
		onHideSecrets: () => void;
	}

	let { result, progress, showSecrets, onHideSecrets }: Props = $props();

	const project = $derived(result.project.name);
	const connections = $derived(result.services.filter((s) => s.connection));
	const failed = $derived(progress.find((p) => p.state === 'failed'));
	const finished = $derived(progressFinished(progress));
</script>

<div class="stack">
	<Notice tone="success">{t('catalog.created', { name: project })}</Notice>

	{#if showSecrets && result.secrets.length}
		<Notice tone="warning" title={t('catalog.secretsTitle')}>
			<div class="stack inner">
				<p class="small">{t('catalog.secretsHelp')}</p>
				{#each result.secrets as secret (secret.name)}
					<div class="secret">
						<span class="mono small"><strong>{secret.name}</strong></span>
						<CopyValue value={secret.value} label={secret.name} />
						{#if secret.used_by.length}
							<span class="small muted">{t('catalog.usedBy')}: <span class="mono">{secret.used_by.join(', ')}</span></span>
						{/if}
					</div>
				{/each}
				<div><Button size="sm" variant="ghost" onclick={onHideSecrets}>{t('catalog.secretsHide')}</Button></div>
			</div>
		</Notice>
	{/if}

	{#if connections.length}
		<div class="stack inner">
			<h3>{t('catalog.connections')}</h3>
			{#each connections as service (service.id)}
				{#if service.connection}
					<div class="secret">
						<span class="mono small"><strong>{service.name}</strong></span>
						<CopyValue value={service.connection.url} label={service.name} />
						{#if service.connection.url_secret}
							<span class="small muted">
								{t('catalog.urlSecretNote', { key: service.connection.url_secret })}
							</span>
						{/if}
					</div>
				{/if}
			{/each}
		</div>
	{/if}

	<div class="stack inner">
		<div class="row">
			<h3>{t('catalog.progressTitle')}</h3>
			{#if !finished}<Spinner />{/if}
		</div>
		<ul class="progress">
			{#each progress as row (row.service)}
				<li>
					<a class="mono" href={servicePath(project, row.service)}>{row.service}</a>
					<Badge tone={progressTone(row.state)}>{tv('catalog.progress', row.state)}</Badge>
					{#if row.deployment && row.state !== 'succeeded' && row.status}
						<span class="small muted">{tv('status', row.status)}</span>
					{/if}
					{#if row.deployment?.error}<span class="small break">{row.deployment.error}</span>{/if}
					{#if row.deployment}
						<a class="small" href="/deployments/{encodeURIComponent(row.deployment.id)}">{t('catalog.viewDeployment')}</a>
					{/if}
				</li>
			{/each}
		</ul>
		{#if failed}
			<Notice tone="danger">{t('catalog.chainStopped', { service: failed.service })}</Notice>
		{:else if finished}
			<Notice tone="success">{t('catalog.allDeployed')}</Notice>
		{/if}
	</div>

	<div><a href="/projects/{encodeURIComponent(project)}">{t('catalog.openProject')}</a></div>
</div>

<style>
	.inner {
		gap: 0.5rem;
	}
	.secret {
		display: flex;
		flex-direction: column;
		gap: 0.25rem;
	}
	.progress {
		list-style: none;
		margin: 0;
		padding: 0;
		display: flex;
		flex-direction: column;
		gap: 0.4rem;
	}
	.progress li {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 0.5rem;
	}
</style>
