<script lang="ts">
	import type { Release } from '../../api/types.ts';
	import { shortId } from '../../format.ts';
	import Badge from '../atoms/Badge.svelte';
	import Time from '../atoms/Time.svelte';
	import ConfirmButton from '../molecules/ConfirmButton.svelte';

	interface Props {
		releases: readonly Release[];
		busy: boolean;
		onRollback: (release: Release) => void;
	}

	let { releases, busy, onRollback }: Props = $props();
</script>

{#if releases.length === 0}
	<p class="muted small">No releases yet: deploy the service first.</p>
{:else}
	<div class="table-wrap">
		<table>
			<thead><tr><th>Release</th><th>Image</th><th>Deployed</th><th><span class="sr-only">Actions</span></th></tr></thead>
			<tbody>
				{#each releases as release, i (release.id)}
					<tr>
						<td class="mono">{shortId(release.id)} {#if i === 0}<Badge tone="success">live</Badge>{/if}</td>
						<td class="mono small break">
							{release.image}
							{#if release.digest}<div class="muted">{release.digest}</div>{/if}
						</td>
						<td class="small"><Time at={release.deployed_at ?? release.created_at} /></td>
						<td class="actions">
							{#if i > 0}
								<ConfirmButton
									size="sm"
									variant="secondary"
									{busy}
									question="Roll back to {shortId(release.id)}?"
									confirmLabel="Roll back"
									onConfirm={() => onRollback(release)}>Roll back</ConfirmButton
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
