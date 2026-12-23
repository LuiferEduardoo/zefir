<script lang="ts">
	import type { EnrollToken } from '../../api/types.ts';
	import { isUsable } from '../../enroll.ts';
	import { t } from '../../i18n/i18n.svelte.ts';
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
	<p class="muted small">{t('ops.enroll.empty')}</p>
{:else}
	<div class="table-wrap">
		<table>
			<thead>
				<tr>
					<th>{t('ops.enroll.token')}</th>
					<th>{t('ops.enroll.nodeName')}</th>
					<th>{t('ops.tags')}</th>
					<th>{t('ops.state')}</th>
					<th>{t('ops.enroll.created')}</th>
					<th>{t('ops.enroll.expires')}</th>
					<th><span class="sr-only">{t('ops.enroll.actions')}</span></th>
				</tr>
			</thead>
			<tbody>
				{#each tokens as token (token.id)}
					<tr>
						<td class="mono small">{shortId(token.id)}</td>
						<td>{token.node_name ?? t('ops.enroll.chosenByAgent')}</td>
						<td>{#each token.tags as tag (tag)}<Badge>{tag}</Badge> {:else}<span class="muted">—</span>{/each}</td>
						<td>
							{#if token.used_at !== null}
								<Badge tone="success">{t('ops.enroll.used')}</Badge>
							{:else if isUsable(token, now)}
								<Badge tone="info">{t('ops.enroll.unused')}</Badge>
							{:else}
								<Badge>{t('ops.enroll.expired')}</Badge>
							{/if}
						</td>
						<td class="small"><Time at={token.created_at} /></td>
						<td class="small"><Time at={token.expires_at} /></td>
						<td class="actions">
							{#if token.used_at === null}
								<ConfirmButton
									size="sm"
									{busy}
									question={t('ops.enroll.deleteQuestion')}
									confirmLabel={t('common.delete')}
									onConfirm={() => onDelete(token)}>{t('common.delete')}</ConfirmButton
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
