<script lang="ts">
	import { ApiError } from '#lib/api/client.ts';
	import type { SessionInfo } from '#lib/api/types.ts';
	import AsyncState from '#lib/components/molecules/AsyncState.svelte';
	import LanguagePicker from '#lib/components/molecules/LanguagePicker.svelte';
	import { i18n, t } from '#lib/i18n/i18n.svelte.ts';
	import Notice from '#lib/components/molecules/Notice.svelte';
	import PageHeader from '#lib/components/molecules/PageHeader.svelte';
	import Section from '#lib/components/molecules/Section.svelte';
	import PasswordForm from '#lib/components/organisms/PasswordForm.svelte';
	import SessionList from '#lib/components/organisms/SessionList.svelte';
	import { Action } from '#lib/stores/action.svelte.ts';
	import { api, session } from '#lib/stores/session.svelte.ts';
	import { toasts } from '#lib/stores/toasts.svelte.ts';
	import { onMount } from 'svelte';

	let sessions = $state<SessionInfo[]>([]);
	let loading = $state(true);
	let loadError = $state<unknown>(null);
	let passwordError = $state<string | null>(null);
	let passwordBusy = $state(false);
	const revoke = new Action();

	async function loadSessions() {
		try {
			sessions = await api.auth.sessions();
			loadError = null;
		} catch (e) {
			loadError = e;
		} finally {
			loading = false;
		}
	}

	onMount(() => void loadSessions());

	async function changePassword(body: { current_password: string; new_password: string }): Promise<boolean> {
		passwordBusy = true;
		passwordError = null;
		try {
			await api.users.changePassword(body);
			toasts.push(t('shell.passwordChanged'));
			await loadSessions();
			return true;
		} catch (e) {
			if (e instanceof ApiError && e.status === 400) passwordError = t('shell.currentPasswordWrong');
			else if (e instanceof ApiError && e.status === 429)
				passwordError = t('shell.tooManyAttempts', { seconds: e.retryAfter ?? 1 });
			else passwordError = e instanceof Error ? e.message : String(e);
			return false;
		} finally {
			passwordBusy = false;
		}
	}

	async function revokeSession(s: SessionInfo) {
		const ok = await revoke.run(async () => {
			await api.auth.revokeSession(s.id);
			return true;
		});
		if (ok) sessions = sessions.filter((x) => x.id !== s.id);
	}
</script>

<PageHeader title={t('nav.account')} subtitle={t('shell.signedInAsSentence', { name: session.username })} />

<Section title={t('language.label')}>
	<LanguagePicker value={i18n.locale} onChange={(locale) => i18n.set(locale)} />
</Section>

<Section title={t('shell.password')}>
	<PasswordForm busy={passwordBusy} error={passwordError} onSubmit={changePassword} />
</Section>

<Section title={t('shell.activeSessions')}>
	<AsyncState {loading} error={loadError}>
		{#if revoke.error}<Notice tone="danger">{revoke.error}</Notice>{/if}
		<SessionList {sessions} onRevoke={revokeSession} />
	</AsyncState>
</Section>
