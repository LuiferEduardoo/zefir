<script lang="ts">
	import type { Build, GithubSource } from '../../api/types.ts';
	import { buildTone, commitSubject, commitUrl, repositoryUrl } from '../../builds.ts';
	import { humanize } from '../../format.ts';
	import { t, tv } from '../../i18n/i18n.svelte.ts';
	import Badge from '../atoms/Badge.svelte';
	import Time from '../atoms/Time.svelte';

	interface Props {
		source: GithubSource;
		/** The service's last build, for its commit. */
		lastBuild: Build | null;
	}

	let { source, lastBuild }: Props = $props();
</script>

<dl class="config small">
	<dt>{t('git.repository')}</dt>
	<dd><a href={repositoryUrl(source.repository)} target="_blank" rel="noopener noreferrer">{source.repository}</a></dd>
	<dt>{t('git.branch')}</dt>
	<dd class="mono">{source.branch}</dd>
	<dt>{t('git.dockerfile')}</dt>
	<dd class="mono break">{source.dockerfile || 'Dockerfile'}</dd>
	<dt>{t('git.context')}</dt>
	<dd class="mono break">{source.context || '.'}</dd>
	{#if source.build_secrets?.length}
		<dt>{t('git.buildSecrets')}</dt>
		<dd class="mono break">{source.build_secrets.join(', ')}</dd>
	{/if}
	<dt>{t('git.autoDeploy')}</dt>
	<dd>{source.auto_deploy === false ? t('git.off') : t('git.on')}</dd>
	<dt>{t('git.lastCommit')}</dt>
	<dd>
		{#if lastBuild}
			<a class="mono" href={commitUrl(source.repository, lastBuild.commit.sha)} target="_blank" rel="noopener noreferrer"
				>{lastBuild.commit.short_sha}</a
			>
			{commitSubject(lastBuild.commit.message)}
			<span class="muted">
				{#if lastBuild.commit.author}{t('git.by', { author: lastBuild.commit.author })} ·{/if}
				<Time at={lastBuild.created_at} />
			</span>
			<Badge tone={buildTone(lastBuild.status)}>{tv('buildStatus', lastBuild.status, humanize)}</Badge>
		{:else}
			<span class="muted">{t('git.noBuildsYet')}</span>
		{/if}
	</dd>
</dl>

<style>
	.config {
		display: grid;
		grid-template-columns: max-content minmax(0, 1fr);
		gap: 0.35rem 1rem;
		margin: 0;
	}
	.config dt {
		font-weight: 600;
		color: var(--text-muted);
	}
	.config dd {
		margin: 0;
	}
</style>
