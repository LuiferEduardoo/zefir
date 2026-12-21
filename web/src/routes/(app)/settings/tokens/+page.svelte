<script lang="ts">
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
	import { SCOPE_HELP, tokenBody } from '#lib/tokens.ts';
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
			tokens = tokens.filter((t) => t.id !== token.id);
			toasts.push(`Token ${token.name} revoked.`);
		}
	}
</script>

<PageHeader title="API tokens" subtitle="Bearer tokens for the zefir CLI, CI and scripts." />

{#if created}
	<SecretOnce label="Token {created.name}" value={created.token} onDone={() => (created = null)} />
{/if}

<AsyncState {loading} error={loadError}>
	{#if revoke.error}<Notice tone="danger">{revoke.error}</Notice>{/if}
	{#if tokens.length === 0}
		<p class="muted small">No tokens.</p>
	{:else}
		<div class="table-wrap">
			<table>
				<thead>
					<tr><th>Name</th><th>Scopes</th><th>Created</th><th>Last used</th><th>Expires</th><th><span class="sr-only">Actions</span></th></tr>
				</thead>
				<tbody>
					{#each tokens as token (token.id)}
						<tr>
							<td>{token.name}</td>
							<td>{#each token.scopes as s (s)}<Badge>{s}</Badge> {/each}</td>
							<td class="small"><Time at={token.created_at} /></td>
							<td class="small">{#if token.last_used_at}<Time at={token.last_used_at} />{:else}<span class="muted">never</span>{/if}</td>
							<td class="small">{#if token.expires_at}<Time at={token.expires_at} />{:else}<span class="muted">never</span>{/if}</td>
							<td class="actions">
								<ConfirmButton size="sm" question="Revoke {token.name}?" confirmLabel="Revoke" onConfirm={() => revokeToken(token)}>
									Revoke
								</ConfirmButton>
							</td>
						</tr>
					{/each}
				</tbody>
			</table>
		</div>
	{/if}
</AsyncState>

<Section title="New token">
	<form class="stack" onsubmit={submit} novalidate>
		<div class="grid">
			<TextField label="Name" placeholder="ci" error={errors.name} bind:value={name} />
			<Field label="Scope" for="scope-{uid}" hint={SCOPE_HELP[scope]}>
				<select id="scope-{uid}" bind:value={scope}>
					<option value="read">read</option>
					<option value="deploy">deploy</option>
					<option value="admin">admin</option>
				</select>
			</Field>
			<TextField label="Expires after (days)" inputmode="numeric" hint="Empty for no expiry." error={errors.ttl} bind:value={ttl} />
		</div>
		{#if create.error}<Notice tone="danger">{create.error}</Notice>{/if}
		<div><Button type="submit" variant="primary" busy={create.busy}>Create token</Button></div>
	</form>
</Section>

<style>
	.actions {
		text-align: right;
	}
</style>
