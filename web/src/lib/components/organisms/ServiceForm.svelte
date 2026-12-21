<script lang="ts">
	import { TIERS } from '../../api/types.ts';
	import type { DraftErrors, ServiceDraft } from '../../service-form.ts';
	import Button from '../atoms/Button.svelte';
	import EnvEditor from '../molecules/EnvEditor.svelte';
	import Field from '../molecules/Field.svelte';
	import ListEditor from '../molecules/ListEditor.svelte';
	import Notice from '../molecules/Notice.svelte';
	import TextField from '../molecules/TextField.svelte';

	interface Props {
		draft: ServiceDraft;
		mode: 'create' | 'update';
		errors: DraftErrors;
		busy: boolean;
		error: string | null;
		onSubmit: () => void;
		onCancel?: () => void;
	}

	let { draft = $bindable(), mode, errors, busy, error, onSubmit, onCancel }: Props = $props();

	const uid = $props.id();
	const tierHelp: Record<string, string> = {
		critical: 'Tier 1: never shed.',
		normal: 'Tier 2: shed under heavy pressure.',
		expendable: 'Tier 3: shed first.'
	};

	function submit(event: SubmitEvent) {
		event.preventDefault();
		onSubmit();
	}
</script>

<form class="stack" onsubmit={submit} novalidate>
	<div class="grid two">
		{#if mode === 'create'}
			<TextField
				label="Name"
				required
				spellcheck={false}
				hint="Lowercase letters, digits and '-', up to 20 characters."
				error={errors.name}
				bind:value={draft.name}
			/>
		{/if}
		<TextField
			label="Image"
			required
			spellcheck={false}
			placeholder="ghcr.io/acme/api:1.4.0"
			hint="Default image for deployments."
			error={errors.image}
			bind:value={draft.image}
		/>
		<Field label="Tier" for="tier-{uid}" hint={tierHelp[draft.tier]}>
			<select id="tier-{uid}" bind:value={draft.tier}>
				{#each TIERS as tier (tier)}<option value={tier}>{tier}</option>{/each}
			</select>
		</Field>
		<TextField
			label="Public port"
			inputmode="numeric"
			placeholder="none (internal)"
			hint="Reached through Caddy. Leave empty for internal services (databases, workers)."
			error={errors.port}
			bind:value={draft.port}
		/>
		<TextField
			label="Stop grace period (s)"
			inputmode="numeric"
			hint="Between SIGTERM and SIGKILL."
			error={errors.stopGraceSecs}
			bind:value={draft.stopGraceSecs}
		/>
	</div>

	<ListEditor
		label="Domains"
		placeholder="api.example.com"
		addLabel="Add domain"
		hint="Served with automatic HTTPS. Requires a public port."
		error={errors.domains}
		bind:items={draft.domains}
	/>

	<EnvEditor bind:rows={draft.env} errorFor={(i) => errors[`env.${i}`]} />

	<ListEditor
		label="Secrets"
		placeholder="DATABASE_URL"
		addLabel="Add secret reference"
		hint="Keys of project or service secrets injected as variables. Each must be set before deploying."
		itemErrors={(i) => errors[`secrets.${i}`]}
		bind:items={draft.secrets}
	/>

	<fieldset class="stack probe">
		<legend>Readiness probe</legend>
		<label class="row small">
			<input type="checkbox" bind:checked={draft.probeEnabled} />
			Custom probe (otherwise a TCP check on the public port)
		</label>
		{#if draft.probeEnabled}
			<div class="grid two">
				<Field label="Kind" for="probe-kind-{uid}">
					<select id="probe-kind-{uid}" bind:value={draft.probe.kind}>
						<option value="http">HTTP (2xx/3xx)</option>
						<option value="tcp">TCP</option>
					</select>
				</Field>
				{#if draft.probe.kind === 'http'}
					<TextField label="Path" error={errors['probe.path']} bind:value={draft.probe.path} />
				{/if}
				<TextField
					label="Port"
					inputmode="numeric"
					placeholder="public port"
					error={errors['probe.port']}
					bind:value={draft.probe.port}
				/>
				<TextField label="Interval (ms)" inputmode="numeric" error={errors['probe.interval_ms']} bind:value={draft.probe.intervalMs} />
				<TextField label="Timeout (ms)" inputmode="numeric" error={errors['probe.timeout_ms']} bind:value={draft.probe.timeoutMs} />
				<TextField
					label="Healthy threshold"
					inputmode="numeric"
					error={errors['probe.healthy_threshold']}
					bind:value={draft.probe.healthyThreshold}
				/>
				<TextField
					label="Unhealthy threshold"
					inputmode="numeric"
					error={errors['probe.unhealthy_threshold']}
					bind:value={draft.probe.unhealthyThreshold}
				/>
			</div>
		{/if}
	</fieldset>

	<Field label="Migration command" for="migrate-{uid}" hint="One argument per line; runs in the new image before each deployment.">
		<textarea id="migrate-{uid}" class="mono" rows="3" spellcheck="false" bind:value={draft.migrateCmd}></textarea>
	</Field>

	{#if Object.keys(errors).length}<Notice tone="danger">Fix the highlighted fields.</Notice>{/if}
	{#if error}<Notice tone="danger">{error}</Notice>{/if}
	<div class="row">
		<Button type="submit" variant="primary" {busy}>{mode === 'create' ? 'Create service' : 'Save changes'}</Button>
		{#if onCancel}<Button variant="ghost" onclick={onCancel}>Cancel</Button>{/if}
	</div>
</form>

<style>
	.two {
		grid-template-columns: repeat(auto-fit, minmax(min(100%, 220px), 1fr));
	}
	fieldset {
		border: 1px solid var(--border);
		border-radius: var(--radius-sm);
		padding: 0.6rem 0.75rem 0.75rem;
		margin: 0;
		min-width: 0;
	}
	.probe {
		gap: 0.6rem;
	}
	legend {
		font-size: 0.85rem;
		font-weight: 600;
		padding: 0 0.25rem;
	}
</style>
