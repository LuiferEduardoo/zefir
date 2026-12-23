<script lang="ts">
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
		normalized && normalized !== host.trim() ? `Saved as ${normalized}.` : 'Images without a registry use docker.io.'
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
			label="Registry host"
			class="mono"
			placeholder="ghcr.io"
			spellcheck="false"
			autocapitalize="off"
			hint={hostHint}
			error={errors.host}
			bind:value={host}
		/>
		<TextField label="Username" autocomplete="off" spellcheck="false" error={errors.username} bind:value={username} />
		<TextField
			label="Password or token"
			type="password"
			autocomplete="new-password"
			placeholder="write-only"
			error={errors.password}
			bind:value={password}
		/>
	</div>
	{#if error}<Notice tone="danger">{error}</Notice>{/if}
	<div>
		<Button type="submit" variant="primary" {busy}>{exists ? 'Replace credential' : 'Save credential'}</Button>
	</div>
</form>
