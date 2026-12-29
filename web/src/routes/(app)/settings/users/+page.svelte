<script lang="ts">
	import { t, tv } from '#lib/i18n/i18n.svelte.ts';
	import type { Scope, User } from '#lib/api/types.ts';
	import Button from '#lib/components/atoms/Button.svelte';
	import AsyncState from '#lib/components/molecules/AsyncState.svelte';
	import Field from '#lib/components/molecules/Field.svelte';
	import Notice from '#lib/components/molecules/Notice.svelte';
	import PageHeader from '#lib/components/molecules/PageHeader.svelte';
	import Section from '#lib/components/molecules/Section.svelte';
	import TextField from '#lib/components/molecules/TextField.svelte';
	import UserTable from '#lib/components/organisms/UserTable.svelte';
	import { SCOPES } from '#lib/scopes.ts';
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
	const changeRole = new Action();

	let username = $state('');
	let password = $state('');
	// The least privilege by default: the form never makes an administrator by accident.
	let role = $state<Scope>('read');
	let touched = $state(false);

	const uid = $props.id();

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
		const user = await create.run(() => api.users.create({ username: username.trim(), password, role }));
		if (user) {
			users = [...users, user];
			username = password = '';
			role = 'read';
			touched = false;
			toasts.push(t('shell.userCreated', { name: user.username }));
		}
	}

	async function setRole(user: User, next: Scope): Promise<boolean> {
		const updated = await changeRole.run(() => api.users.setRole(user.id, next));
		if (!updated) return false;
		users = users.map((u) => (u.id === updated.id ? updated : u));
		toasts.push(t('shell.roleChanged', { name: updated.username, role: tv('role', updated.role) }));
		return true;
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
	{#if changeRole.error}<Notice tone="danger">{changeRole.error}</Notice>{/if}
	{#if remove.error}<Notice tone="danger">{remove.error}</Notice>{/if}
	<UserTable {users} {me} busy={changeRole.busy} onRole={setRole} onDelete={deleteUser} />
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
			<Field label={t('shell.role')} for="role-{uid}" hint={t(`shell.roleHelp.${role}`)}>
				<select id="role-{uid}" bind:value={role}>
					{#each SCOPES as option (option)}<option value={option}>{tv('role', option)}</option>{/each}
				</select>
			</Field>
		</div>
		{#if create.error}<Notice tone="danger">{create.error}</Notice>{/if}
		<div><Button type="submit" variant="primary" busy={create.busy}>{t('shell.createUser')}</Button></div>
	</form>
</Section>
