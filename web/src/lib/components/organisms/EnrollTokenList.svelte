<script lang="ts">
	import type { EnrollToken } from '../../api/types.ts';
	import { isUsable } from '../../enroll.ts';
	import { shortId } from '../../format.ts';
	import Badge from '../atoms/Badge.svelte';
	import Time from '../atoms/Time.svelte';
	import ConfirmButton from '../molecules/ConfirmButton.svelte';

	interface Props {
		tokens: readonly EnrollToken[];
		now: number;
		busy?: boolean;
		onDelete: (token: EnrollToken) => void;
	}

	let { tokens, now, busy = false, onDelete }: Props = $props();
</script>

{#if tokens.length === 0}
	<p class="muted small">No enrollment token.</p>
{:else}
	<div class="table-wrap">
		<table>
			<thead>
				<tr>
					<th>Token</th>
					<th>Node name</th>
					<th>Tags</th>
					<th>State</th>
					<th>Created</th>
					<th>Expires</th>
					<th><span class="sr-only">Actions</span></th>
				</tr>
			</thead>
			<tbody>
				{#each tokens as token (token.id)}
					<tr>
						<td class="mono small">{shortId(token.id)}</td>
						<td>{token.node_name ?? 'chosen by the agent'}</td>
						<td>{#each token.tags as tag (tag)}<Badge>{tag}</Badge> {:else}<span class="muted">—</span>{/each}</td>
						<td>
							{#if token.used_at !== null}
								<Badge tone="success">used</Badge>
							{:else if isUsable(token, now)}
								<Badge tone="info">unused</Badge>
							{:else}
								<Badge>expired</Badge>
							{/if}
						</td>
						<td class="small"><Time at={token.created_at} /></td>
						<td class="small"><Time at={token.expires_at} /></td>
						<td class="actions">
							{#if token.used_at === null}
								<ConfirmButton
									size="sm"
									{busy}
									question="Delete this token? It can no longer enroll a node."
									confirmLabel="Delete"
									onConfirm={() => onDelete(token)}>Delete</ConfirmButton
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
