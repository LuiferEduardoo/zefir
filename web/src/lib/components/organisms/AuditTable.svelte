<script lang="ts">
	import { t, tv } from '../../i18n/i18n.svelte.ts';
	import type { AuditEntry } from '../../api/types.ts';
	import { formatTimestamp } from '../../format.ts';
	import Badge from '../atoms/Badge.svelte';

	interface Props {
		entries: readonly AuditEntry[];
	}

	let { entries }: Props = $props();

	const statusTone = (status: number | null) =>
		status === null ? 'neutral' : status < 300 ? 'success' : status < 500 ? 'warning' : 'danger';
	const hasDetails = (e: AuditEntry) => e.details && Object.keys(e.details).length > 0;
</script>

{#if entries.length === 0}
	<p class="muted small">{t('shell.auditEmpty')}</p>
{:else}
	<div class="table-wrap">
		<table>
			<thead>
				<tr>
					<th>{t('shell.colTime')}</th>
					<th>{t('shell.colActor')}</th>
					<th>{t('shell.colAction')}</th>
					<th>{t('shell.colTarget')}</th>
					<th>{t('shell.colStatus')}</th>
					<th>{t('shell.colIp')}</th>
				</tr>
			</thead>
			<tbody>
				{#each entries as e (e.id)}
					<tr>
						<td class="small mono nowrap">{formatTimestamp(e.at)}</td>
						<td class="small">{e.actor.name ?? e.actor.id ?? '—'} <span class="muted">({tv('shell.actorKind', e.actor.kind)})</span></td>
						<td class="mono small">
							{e.action}
							{#if hasDetails(e)}<div class="muted break">{JSON.stringify(e.details)}</div>{/if}
						</td>
						<td class="mono small break">{e.target}</td>
						<td>{#if e.status !== null}<Badge tone={statusTone(e.status)}>{e.status}</Badge>{/if}</td>
						<td class="mono small">{e.ip ?? '—'}</td>
					</tr>
				{/each}
			</tbody>
		</table>
	</div>
{/if}

<style>
	.nowrap {
		white-space: nowrap;
	}
</style>
