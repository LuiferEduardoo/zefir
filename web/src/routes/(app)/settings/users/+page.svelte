<script lang="ts">
	import { t } from '#lib/i18n/i18n.svelte.ts';
	import type { User } from '#lib/api/types.ts';
	import Badge from '#lib/components/atoms/Badge.svelte';
	import Button from '#lib/components/atoms/Button.svelte';
	import Time from '#lib/components/atoms/Time.svelte';
	import AsyncState from '#lib/components/molecules/AsyncState.svelte';
	import ConfirmButton from '#lib/components/molecules/ConfirmButton.svelte';
	import Notice from '#lib/components/molecules/Notice.svelte';
	import PageHeader from '#lib/components/molecules/PageHeader.svelte';
	import Section from '#lib/components/molecules/Section.svelte';
	import TextField from '#lib/components/molecules/TextField.svelte';
	import { Action } from '#lib/stores/action.svelte.ts';
	import { api, session } from '#lib/stores/session.svelte.ts';
	import { toasts } from '#lib/stores/toasts.svelte.ts';
	import { PASSWORD_MIN, validatePassword, validateUsername } from '#lib/validation.ts';
	import { onMount } from 'svelte';

	let users = $state<User[]>([]);
	let loading = $state(true);
	let loadError = $state<unknown>(null);
	const remove = new Action();
	const create = new Action();

	let username = $state('');
	let password = $state('');
	let touched = $state(false);

	const me = $derived(session.principal?.user?.id);

	onMount(async () => {
		try {
			users = await api.users.list();
		} catch (e) {
			loadError = e;
		} finally {
			loading = false;
		}
	});

	async function submit(event: SubmitEvent) {
		event.preventDefault();
		touched = true;
		if (validateUsername(username) || validatePassword(password)) return;
		const user = await create.run(() => api.users.create({ username: username.trim(), password }));
		if (user) {
			users = [...users, user];
			username = password = '';
			touched = false;
			toasts.push(t('shell.userCreated', { name: user.username }));
		}
	}

	async function deleteUser(user: User) {
		const ok = await remove.run(async () => {
			await api.users.remove(user.id);
			return true;
		});
		if (ok) {
			users = users.filter((u) => u.id !== user.id);
			toasts.push(t('shell.userDeleted', { name: user.username }));
		}
	}
</script>

<PageHeader title={t('nav.users')} subtitle={t('shell.usersSubtitle')} />

<AsyncState {loading} error={loadError}>
	{#if remove.error}<Notice tone="danger">{remove.error}</Notice>{/if}
	<div class="table-wrap">
		<table>
			<thead>
				<tr>
					<th>{t('shell.username')}</th>
					<th>{t('shell.colCreated')}</th>
					<th>{t('shell.colUpdated')}</th>
					<th><span class="sr-only">{t('shell.colActions')}</span></th>
				</tr>
			</thead>
			<tbody>
				{#each users as user (user.id)}
					<tr>
						<td>{user.username} {#if user.id === me}<Badge tone="accent">{t('shell.you')}</Badge>{/if}</td>
						<td class="small"><Time at={user.created_at} /></td>
						<td class="small"><Time at={user.updated_at} /></td>
						<td class="actions">
							{#if user.id !== me}
								<ConfirmButton
									size="sm"
									question={t('shell.userDeleteQuestion', { name: user.username })}
									confirmLabel={t('common.delete')}
									onConfirm={() => deleteUser(user)}>{t('common.delete')}</ConfirmButton
								>
							{/if}
						</td>
					</tr>
				{/each}
			</tbody>
		</table>
	</div>
</AsyncState>

<Section title={t('shell.newUser')}>
	<form class="stack" onsubmit={submit} novalidate autocomplete="off">
		<div class="grid">
			<TextField label={t('shell.username')} error={touched ? validateUsername(username) : null} bind:value={username} />
			<TextField
				label={t('shell.password')}
				type="password"
				autocomplete="new-password"
				hint={t('shell.passwordHint', { min: PASSWORD_MIN })}
				error={touched ? validatePassword(password) : null}
				bind:value={password}
			/>
		</div>
		{#if create.error}<Notice tone="danger">{create.error}</Notice>{/if}
		<div><Button type="submit" variant="primary" busy={create.busy}>{t('shell.createUser')}</Button></div>
	</form>
</Section>

<style>
	.actions {
		text-align: right;
	}
</style>
