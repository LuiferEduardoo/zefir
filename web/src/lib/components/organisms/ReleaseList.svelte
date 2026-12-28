<script lang="ts">
	import type { Release } from '../../api/types.ts';
	import { shortId } from '../../format.ts';
	import { t } from '../../i18n/i18n.svelte.ts';
	import Badge from '../atoms/Badge.svelte';
	import Time from '../atoms/Time.svelte';
	import ConfirmButton from '../molecules/ConfirmButton.svelte';

	interface Props {
		releases: readonly Release[];
		busy: boolean;
		/** Without it (the user may not deploy) no release can be rolled back to. */
		onRollback?: (release: Release) => void;
	}

	let { releases, busy, onRollback }: Props = $props();
</script>

{#if releases.length === 0}
	<p class="muted small">{t('workloads.noReleases')}</p>
{:else}
	<div class="table-wrap">
		<table>
			<thead
			><tr
				><th>{t('workloads.release')}</th><th>{t('workloads.image')}</th><th>{t('workloads.deployed')}</th><th
					><span class="sr-only">{t('workloads.actions')}</span></th
				></tr
			></thead
		>
			<tbody>
				{#each releases as release, i (release.id)}
					<tr>
						<td class="mono">{shortId(release.id)} {#if i === 0}<Badge tone="success">{t('workloads.live')}</Badge>{/if}</td>
						<td class="mono small break">
							{release.image}
							{#if release.digest}<div class="muted">{release.digest}</div>{/if}
						</td>
						<td class="small"><Time at={release.deployed_at ?? release.created_at} /></td>
						<td class="actions">
							{#if onRollback && i > 0}
								<ConfirmButton
									size="sm"
									variant="secondary"
									{busy}
									question={t('workloads.rollBackToQuestion', { release: shortId(release.id) })}
									confirmLabel={t('workloads.rollBack')}
									onConfirm={() => onRollback(release)}>{t('workloads.rollBack')}</ConfirmButton
								>
							{/if}
						</td>
					</tr>
				{/each}
			</tbody>
		</table>
	</div>
{/if}

<style>
	.actions {
		text-align: right;
	}
</style>
