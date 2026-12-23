<script lang="ts">
	import type { Build, ServiceRef } from '../../api/types.ts';
	import { buildTone, commitSubject, commitUrl } from '../../builds.ts';
	import { humanize, shortId } from '../../format.ts';
	import { t, tv } from '../../i18n/i18n.svelte.ts';
	import Badge from '../atoms/Badge.svelte';
	import Time from '../atoms/Time.svelte';
	import ConfirmButton from '../molecules/ConfirmButton.svelte';

	interface Props {
		builds: readonly Build[];
		/** `owner/name`, to link commits to GitHub. */
		repository?: string;
		/** The service of the listing, passed to the build page. */
		service?: Pick<ServiceRef, 'project' | 'name'>;
		busy?: boolean;
		/** Builds and deploys a build's commit again; no action column without it. */
		onRedeploy?: (build: Build) => void;
		empty?: string;
	}

	let { builds, repository, service, busy = false, onRedeploy, empty }: Props = $props();

	function href(build: Build): string {
		if (!service) return `/builds/${encodeURIComponent(build.id)}`;
		const query = new URLSearchParams({ project: service.project, service: service.name });
		return `/builds/${encodeURIComponent(build.id)}?${query.toString()}`;
	}
</script>

{#if builds.length === 0}
	<p class="muted small">{empty ?? t('git.noBuilds.list')}</p>
{:else}
	<div class="table-wrap">
		<table>
			<thead>
				<tr>
					<th>{t('git.colBuild')}</th>
					<th>{t('workloads.status')}</th>
					<th>{t('git.colCommit')}</th>
					<th>{t('workloads.trigger')}</th>
					<th>{t('git.colCreated')}</th>
					<th>{t('git.colFinished')}</th>
					{#if onRedeploy}<th><span class="sr-only">{t('shell.colActions')}</span></th>{/if}
				</tr>
			</thead>
			<tbody>
				{#each builds as build (build.id)}
					<tr>
						<td>
							<a class="mono" href={href(build)}>{shortId(build.id)}</a>
							{#if build.image}<div class="small muted mono break">{build.image}</div>{/if}
						</td>
						<td>
							<Badge tone={buildTone(build.status)}>{tv('buildStatus', build.status, humanize)}</Badge>
							{#if build.error}<div class="small error break">{build.error}</div>{/if}
						</td>
						<td class="small">
							{#if repository}
								<a class="mono" href={commitUrl(repository, build.commit.sha)} target="_blank" rel="noopener noreferrer"
									>{build.commit.short_sha}</a
								>
							{:else}
								<span class="mono">{build.commit.short_sha}</span>
							{/if}
							{#if commitSubject(build.commit.message)}<div class="break">{commitSubject(build.commit.message)}</div>{/if}
							{#if build.commit.author}<div class="muted">{t('git.by', { author: build.commit.author })}</div>{/if}
						</td>
						<td class="small">{tv('trigger', build.trigger)}</td>
						<td class="small"><Time at={build.created_at} /></td>
						<td class="small"><Time at={build.finished_at} /></td>
						{#if onRedeploy}
							<td class="actions">
								<ConfirmButton
									size="sm"
									variant="secondary"
									{busy}
									question={t('git.redeployQuestion', { sha: build.commit.short_sha })}
									confirmLabel={t('git.redeploy')}
									onConfirm={() => onRedeploy(build)}>{t('git.redeploy')}</ConfirmButton
								>
							</td>
						{/if}
					</tr>
				{/each}
			</tbody>
		</table>
	</div>
{/if}

<style>
	.error {
		color: var(--danger);
	}
	.actions {
		text-align: right;
	}
</style>
