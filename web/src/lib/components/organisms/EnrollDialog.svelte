<script lang="ts">
	import type { CreatedEnrollToken } from '../../api/types.ts';
	import { installCommand, TTL_MAX_MINUTES, type EnrollDraft } from '../../enroll.ts';
	import { t } from '../../i18n/i18n.svelte.ts';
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

	/** A message split around its `{placeholders}`, which the markup fills with elements. */
	const parts = (message: string): string[] => message.split(/(\{\w+\})/).filter(Boolean);

	function submit(event: SubmitEvent) {
		event.preventDefault();
		onSubmit();
	}
</script>

<!-- Escape closes a modal dialog natively: report it so the token is dropped. -->
<dialog bind:this={dialog} aria-labelledby="enroll-title" onclose={() => open && onClose()}>
	<div class="stack">
		<h2 id="enroll-title">{t('ops.fleet.enrollNode')}</h2>
		{#if created && install}
			<SecretOnce
				label={created.node_name
					? t('ops.enroll.installCommandFor', { name: created.node_name })
					: t('ops.enroll.installCommand')}
				value={install.command}
				onDone={onClose}
			/>
			{#if !install.complete}
				<Notice tone="warning">
					{#each parts(t('ops.enroll.noGrpcAddress')) as part, i (i)}{#if part === '{setting}'}<code
								>grpc.server_names</code
							>{:else if part === '{flag}'}<code>--cp</code>{:else if part === '{example}'}<code
								>https://cp.example.com:8444</code
							>{:else}{part}{/if}{/each}
				</Notice>
			{/if}
			<p class="small muted">
				{#each parts(t('ops.enroll.runIt')) as part, i (i)}{#if part === '{agent}'}<code>zefir-agent</code
						>{:else if part === '{expires}'}<Time at={created.expires_at} />{:else if part === '{ca}'}<code
							class="break">{created.ca_sha256}</code
						>{:else}{part}{/if}{/each}
			</p>
		{:else}
			<p class="small muted">{t('ops.enroll.intro')}</p>
			<form class="stack" onsubmit={submit} novalidate>
				<TextField label={t('ops.enroll.nodeName')} spellcheck={false} placeholder="edge-1" error={errors.name} bind:value={draft.name} />
				<TextField
					label={t('ops.tags')}
					spellcheck={false}
					placeholder="prod, arm64"
					hint={t('ops.enroll.tagsHint')}
					error={errors.tags}
					bind:value={draft.tags}
				/>
				<TextField
					label={t('ops.enroll.ttl')}
					inputmode="numeric"
					hint={t('ops.enroll.ttlHint', { max: TTL_MAX_MINUTES })}
					error={errors.ttlMinutes}
					bind:value={draft.ttlMinutes}
				/>
				{#if error}<Notice tone="danger">{error}</Notice>{/if}
				<div class="row">
					<Button type="submit" variant="primary" {busy}>{t('ops.enroll.createToken')}</Button>
					<Button variant="ghost" onclick={onClose}>{t('common.cancel')}</Button>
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
