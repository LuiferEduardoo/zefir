<script lang="ts">
	import { t, tv } from '#lib/i18n/i18n.svelte.ts';
	import type { ApiToken, Scope } from '#lib/api/types.ts';
	import Badge from '#lib/components/atoms/Badge.svelte';
	import Button from '#lib/components/atoms/Button.svelte';
	import Time from '#lib/components/atoms/Time.svelte';
	import AsyncState from '#lib/components/molecules/AsyncState.svelte';
	import ConfirmButton from '#lib/components/molecules/ConfirmButton.svelte';
	import Field from '#lib/components/molecules/Field.svelte';
	import Notice from '#lib/components/molecules/Notice.svelte';
	import PageHeader from '#lib/components/molecules/PageHeader.svelte';
	import SecretOnce from '#lib/components/molecules/SecretOnce.svelte';
	import Section from '#lib/components/molecules/Section.svelte';
	import TextField from '#lib/components/molecules/TextField.svelte';
	import { Action } from '#lib/stores/action.svelte.ts';
	import { api } from '#lib/stores/session.svelte.ts';
	import { toasts } from '#lib/stores/toasts.svelte.ts';
	import { scopeHelp, tokenBody } from '#lib/tokens.ts';
	import { onMount } from 'svelte';

	let tokens = $state<ApiToken[]>([]);
	let loading = $state(true);
	let loadError = $state<unknown>(null);
	const create = new Action();
	const revoke = new Action();

	let name = $state('');
	let scope = $state<Scope>('deploy');
	let ttl = $state('90');
	let errors = $state<Record<string, string>>({});
	let created = $state<{ name: string; token: string } | null>(null);

	const uid = $props.id();

	onMount(async () => {
		try {
			tokens = await api.tokens.list();
		} catch (e) {
			loadError = e;
		} finally {
			loading = false;
		}
	});

	async function submit(event: SubmitEvent) {
		event.preventDefault();
		const result = tokenBody(name, scope, ttl);
		errors = result.errors;
		if (!result.body) return;
		const body = result.body;
		const token = await create.run(() => api.tokens.create(body));
		if (token) {
			const { token: plaintext, ...metadata } = token;
			created = { name: token.name, token: plaintext };
			tokens = [metadata, ...tokens];
			name = '';
		}
	}

	async function revokeToken(token: ApiToken) {
		const ok = await revoke.run(async () => {
			await api.tokens.revoke(token.id);
			return true;
		});
		if (ok) {
			tokens = tokens.filter((x) => x.id !== token.id);
			toasts.push(t('shell.tokenRevoked', { name: token.name }));
		}
	}
</script>

<PageHeader title={t('nav.tokens')} subtitle={t('shell.tokensSubtitle')} />

{#if created}
	<SecretOnce label={t('shell.tokenLabel', { name: created.name })} value={created.token} onDone={() => (created = null)} />
{/if}

<AsyncState {loading} error={loadError}>
	{#if revoke.error}<Notice tone="danger">{revoke.error}</Notice>{/if}
	{#if tokens.length === 0}
		<p class="muted small">{t('shell.tokensEmpty')}</p>
	{:else}
		<div class="table-wrap">
			<table>
				<thead>
					<tr>
						<th>{t('shell.name')}</th>
						<th>{t('shell.colScopes')}</th>
						<th>{t('shell.colCreated')}</th>
						<th>{t('shell.colLastUsed')}</th>
						<th>{t('shell.colExpires')}</th>
						<th><span class="sr-only">{t('shell.colActions')}</span></th>
					</tr>
				</thead>
				<tbody>
					{#each tokens as token (token.id)}
						<tr>
							<td>{token.name}</td>
							<td>{#each token.scopes as s (s)}<Badge>{tv('scope', s)}</Badge> {/each}</td>
							<td class="small"><Time at={token.created_at} /></td>
							<td class="small">{#if token.last_used_at}<Time at={token.last_used_at} />{:else}<span class="muted">{t('shell.never')}</span>{/if}</td>
							<td class="small">{#if token.expires_at}<Time at={token.expires_at} />{:else}<span class="muted">{t('shell.never')}</span>{/if}</td>
							<td class="actions">
								<ConfirmButton size="sm" question={t('shell.tokenRevokeQuestion', { name: token.name })}
									confirmLabel={t('shell.revoke')} onConfirm={() => revokeToken(token)}>
									{t('shell.revoke')}
								</ConfirmButton>
							</td>
						</tr>
					{/each}
				</tbody>
			</table>
		</div>
	{/if}
</AsyncState>

<Section title={t('shell.newToken')}>
	<form class="stack" onsubmit={submit} novalidate>
		<div class="grid">
			<TextField label={t('shell.name')} placeholder="ci" error={errors.name} bind:value={name} />
			<Field label={t('shell.scope')} for="scope-{uid}" hint={scopeHelp(scope)}>
				<select id="scope-{uid}" bind:value={scope}>
					<option value="read">{t('scope.read')}</option>
					<option value="deploy">{t('scope.deploy')}</option>
					<option value="admin">{t('scope.admin')}</option>
				</select>
			</Field>
			<TextField label={t('shell.tokenTtl')} inputmode="numeric" hint={t('shell.tokenTtlHint')} error={errors.ttl} bind:value={ttl} />
		</div>
		{#if create.error}<Notice tone="danger">{create.error}</Notice>{/if}
		<div><Button type="submit" variant="primary" busy={create.busy}>{t('shell.createToken')}</Button></div>
	</form>
</Section>

<style>
	.actions {
		text-align: right;
	}
</style>
