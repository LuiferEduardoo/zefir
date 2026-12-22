<script lang="ts">
	import type { CreatedEnrollToken } from '../../api/types.ts';
	import { installCommand, TTL_MAX_MINUTES, type EnrollDraft } from '../../enroll.ts';
	import Button from '../atoms/Button.svelte';
	import Time from '../atoms/Time.svelte';
	import Notice from '../molecules/Notice.svelte';
	import SecretOnce from '../molecules/SecretOnce.svelte';
	import TextField from '../molecules/TextField.svelte';

	interface Props {
		open: boolean;
		draft: EnrollDraft;
		errors: Record<string, string>;
		busy: boolean;
		error: string | null;
		/** The created token: shown once, then dropped by the caller on close. */
		created: CreatedEnrollToken | null;
		onSubmit: () => void;
		onClose: () => void;
	}

	let { open, draft = $bindable(), errors, busy, error, created, onSubmit, onClose }: Props = $props();

	let dialog = $state<HTMLDialogElement | null>(null);

	$effect(() => {
		if (!dialog) return;
		if (open && !dialog.open) dialog.showModal();
		else if (!open && dialog.open) dialog.close();
	});

	const install = $derived(created ? installCommand(created) : null);

	function submit(event: SubmitEvent) {
		event.preventDefault();
		onSubmit();
	}
</script>

<!-- Escape closes a modal dialog natively: report it so the token is dropped. -->
<dialog bind:this={dialog} aria-labelledby="enroll-title" onclose={() => open && onClose()}>
	<div class="stack">
		<h2 id="enroll-title">Enroll a node</h2>
		{#if created && install}
			<SecretOnce
				label="Install command{created.node_name ? ` for ${created.node_name}` : ''}"
				value={install.command}
				onDone={onClose}
			/>
			{#if !install.complete}
				<Notice tone="warning">
					The server does not know its public gRPC address (<code>grpc.server_names</code> is not set): replace
					<code>--cp</code> with the address nodes reach, for example <code>https://cp.example.com:8444</code>.
				</Notice>
			{/if}
			<p class="small muted">
				Run it on the new node, where <code>zefir-agent</code> is installed. The token enrolls one node and expires
				<Time at={created.expires_at} />. The agent pins the Control Plane's CA
				(<code class="break">{created.ca_sha256}</code>).
			</p>
		{:else}
			<p class="small muted">
				Creates a one-time token and the command that enrolls a node with it. Leave the name and tags empty to let
				the agent choose them.
			</p>
			<form class="stack" onsubmit={submit} novalidate>
				<TextField label="Node name" spellcheck={false} placeholder="edge-1" error={errors.name} bind:value={draft.name} />
				<TextField
					label="Tags"
					spellcheck={false}
					placeholder="prod, arm64"
					hint="Separated by commas or spaces."
					error={errors.tags}
					bind:value={draft.tags}
				/>
				<TextField
					label="Expires after (minutes)"
					inputmode="numeric"
					hint="At most {TTL_MAX_MINUTES} (24 hours)."
					error={errors.ttlMinutes}
					bind:value={draft.ttlMinutes}
				/>
				{#if error}<Notice tone="danger">{error}</Notice>{/if}
				<div class="row">
					<Button type="submit" variant="primary" {busy}>Create token</Button>
					<Button variant="ghost" onclick={onClose}>Cancel</Button>
				</div>
			</form>
		{/if}
	</div>
</dialog>

<style>
	dialog {
		width: min(36rem, calc(100vw - 2rem));
		border: 1px solid var(--border);
		border-radius: var(--radius);
		background: var(--surface);
		color: var(--text);
		padding: 1.25rem;
	}
	dialog::backdrop {
		background: rgb(0 0 0 / 45%);
	}
	h2 {
		margin: 0;
	}
</style>
