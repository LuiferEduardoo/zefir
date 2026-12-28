<script lang="ts">
	import type { Scope, User } from '../../api/types.ts';
	import { t, tv } from '../../i18n/i18n.svelte.ts';
	import { SCOPES } from '../../scopes.ts';
	import Badge from '../atoms/Badge.svelte';
	import Time from '../atoms/Time.svelte';
	import ConfirmButton from '../molecules/ConfirmButton.svelte';

	interface Props {
		users: readonly User[];
		/** The signed-in user, who cannot change their own role or delete themselves. */
		me: string | undefined;
		busy?: boolean;
		/** Resolves to false when the role did not change (the selector then goes back). */
		onRole: (user: User, role: Scope) => Promise<boolean>;
		onDelete: (user: User) => void;
	}

	let { users, me, busy = false, onRole, onDelete }: Props = $props();

	async function changeRole(select: HTMLSelectElement, user: User) {
		if (!(await onRole(user, select.value as Scope))) select.value = user.role;
	}
</script>

<div class="table-wrap">
	<table>
		<thead>
			<tr>
				<th>{t('shell.username')}</th>
				<th>{t('shell.role')}</th>
				<th>{t('shell.colCreated')}</th>
				<th>{t('shell.colUpdated')}</th>
				<th><span class="sr-only">{t('shell.colActions')}</span></th>
			</tr>
		</thead>
		<tbody>
			{#each users as user (user.id)}
				<tr>
					<td>{user.username} {#if user.id === me}<Badge tone="accent">{t('shell.you')}</Badge>{/if}</td>
					<td>
						{#if user.id === me}
							{tv('role', user.role)}
						{:else}
							<select
								aria-label={t('shell.roleOf', { name: user.username })}
								value={user.role}
								disabled={busy}
								onchange={(e) => changeRole(e.currentTarget, user)}
							>
								{#each SCOPES as role (role)}<option value={role}>{tv('role', role)}</option>{/each}
							</select>
						{/if}
					</td>
					<td class="small"><Time at={user.created_at} /></td>
					<td class="small"><Time at={user.updated_at} /></td>
					<td class="actions">
						{#if user.id !== me}
							<ConfirmButton
								size="sm"
								question={t('shell.userDeleteQuestion', { name: user.username })}
								confirmLabel={t('common.delete')}
								onConfirm={() => onDelete(user)}>{t('common.delete')}</ConfirmButton
							>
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
	select {
		width: auto;
		padding: 0.15rem 0.4rem;
	}
</style>
