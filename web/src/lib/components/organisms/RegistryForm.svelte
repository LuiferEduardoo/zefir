<script lang="ts">
	import { t } from '../../i18n/i18n.svelte.ts';
	import { normalizeRegistryHost, submitRegistryForm, type RegistryRequest } from '../../registry-form.ts';
	import Button from '../atoms/Button.svelte';
	import Notice from '../molecules/Notice.svelte';
	import TextField from '../molecules/TextField.svelte';

	interface Props {
		/** Hosts that already have a credential (saving one of them replaces it). */
		hosts: readonly string[];
		busy: boolean;
		error: string | null;
		/** Resolves to true once saved (the form then clears every field). */
		onSubmit: (request: RegistryRequest) => Promise<boolean>;
	}

	let { hosts, busy, error, onSubmit }: Props = $props();

	let host = $state('');
	let username = $state('');
	let password = $state('');
	let errors = $state<Record<string, string>>({});

	const normalized = $derived(normalizeRegistryHost(host));
	const exists = $derived(normalized !== '' && hosts.includes(normalized));
	const hostHint = $derived(
		normalized && normalized !== host.trim()
			? t('shell.registryHostSavedAs', { host: normalized })
			: t('shell.registryHostDefault')
	);

	async function submit(event: SubmitEvent) {
		event.preventDefault();
		const next = await submitRegistryForm({ host, username, password }, onSubmit);
		errors = next.errors;
		({ host, username, password } = next.fields);
	}
</script>

<form class="stack" onsubmit={submit} novalidate autocomplete="off">
	<div class="grid">
		<TextField
			label={t('shell.registryHost')}
			class="mono"
			placeholder="ghcr.io"
			spellcheck="false"
			autocapitalize="off"
			hint={hostHint}
			error={errors.host}
			bind:value={host}
		/>
		<TextField label={t('shell.username')} autocomplete="off" spellcheck="false" error={errors.username} bind:value={username} />
		<TextField
			label={t('shell.registryPassword')}
			type="password"
			autocomplete="new-password"
			placeholder={t('shell.writeOnly')}
			error={errors.password}
			bind:value={password}
		/>
	</div>
	{#if error}<Notice tone="danger">{error}</Notice>{/if}
	<div>
		<Button type="submit" variant="primary" {busy}>{exists ? t('shell.registryReplace') : t('shell.registrySave')}</Button>
	</div>
</form>
