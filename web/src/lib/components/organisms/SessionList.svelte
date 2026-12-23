<script lang="ts">
	import { t } from '../../i18n/i18n.svelte.ts';
	import type { SessionInfo } from '../../api/types.ts';
	import Badge from '../atoms/Badge.svelte';
	import Time from '../atoms/Time.svelte';
	import ConfirmButton from '../molecules/ConfirmButton.svelte';

	interface Props {
		sessions: readonly SessionInfo[];
		onRevoke: (session: SessionInfo) => void;
	}

	let { sessions, onRevoke }: Props = $props();
</script>

<div class="table-wrap">
	<table>
		<thead>
			<tr>
				<th>{t('shell.colClient')}</th>
				<th>{t('shell.colIp')}</th>
				<th>{t('shell.colSignedIn')}</th>
				<th>{t('shell.colLastSeen')}</th>
				<th>{t('shell.colExpires')}</th>
				<th><span class="sr-only">{t('shell.colActions')}</span></th>
			</tr>
		</thead>
		<tbody>
			{#each sessions as s (s.id)}
				<tr>
					<td class="small break">
						{s.user_agent ?? t('shell.unknownClient')}
						{#if s.current}<Badge tone="accent">{t('shell.thisSession')}</Badge>{/if}
					</td>
					<td class="mono small">{s.ip ?? '—'}</td>
					<td class="small"><Time at={s.created_at} /></td>
					<td class="small"><Time at={s.last_seen_at} /></td>
					<td class="small"><Time at={s.expires_at} /></td>
					<td class="actions">
						{#if !s.current}
							<ConfirmButton size="sm" question={t('shell.sessionRevokeQuestion')}
								confirmLabel={t('shell.revoke')} onConfirm={() => onRevoke(s)}>
								{t('shell.revoke')}
							</ConfirmButton>
						{/if}
					</td>
				</tr>
			{/each}
		</tbody>
	</table>
</div>

<style>
	.actions {
		text-align: right;
	}
</style>
