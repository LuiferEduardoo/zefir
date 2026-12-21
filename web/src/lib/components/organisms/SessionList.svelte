<script lang="ts">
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
			<tr><th>Client</th><th>IP</th><th>Signed in</th><th>Last seen</th><th>Expires</th><th><span class="sr-only">Actions</span></th></tr>
		</thead>
		<tbody>
			{#each sessions as s (s.id)}
				<tr>
					<td class="small break">
						{s.user_agent ?? 'Unknown client'}
						{#if s.current}<Badge tone="accent">this session</Badge>{/if}
					</td>
					<td class="mono small">{s.ip ?? '—'}</td>
					<td class="small"><Time at={s.created_at} /></td>
					<td class="small"><Time at={s.last_seen_at} /></td>
					<td class="small"><Time at={s.expires_at} /></td>
					<td class="actions">
						{#if !s.current}
							<ConfirmButton size="sm" question="Sign this session out?" confirmLabel="Revoke" onConfirm={() => onRevoke(s)}>
								Revoke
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
