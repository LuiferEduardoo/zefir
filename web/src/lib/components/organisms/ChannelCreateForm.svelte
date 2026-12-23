<script lang="ts">
	import { SEVERITIES, type AlertChannelCreate, type ChannelKind, type Severity } from '../../api/types.ts';
	import { buildChannelConfig, emptyChannelFields } from '../../channel-form.ts';
	import { t, tv } from '../../i18n/i18n.svelte.ts';
	import Button from '../atoms/Button.svelte';
	import Field from '../molecules/Field.svelte';
	import Notice from '../molecules/Notice.svelte';
	import TextField from '../molecules/TextField.svelte';
	import ChannelConfigFields from './ChannelConfigFields.svelte';

	interface Props {
		busy: boolean;
		error: string | null;
		/** Resolves to true once created (the form then resets). */
		onCreate: (body: AlertChannelCreate) => Promise<boolean>;
	}

	let { busy, error, onCreate }: Props = $props();

	const uid = $props.id();
	let name = $state('');
	let kind = $state<ChannelKind>('telegram');
	let minSeverity = $state<Severity>('warning');
	let fields = $state(emptyChannelFields());
	let errors = $state<Record<string, string>>({});

	async function submit(event: SubmitEvent) {
		event.preventDefault();
		const result = buildChannelConfig(kind, fields);
		errors = { ...result.errors, ...(name.trim() ? {} : { name: t('ops.channel.nameRequired') }) };
		if (!result.config || !name.trim()) return;
		if (await onCreate({ name: name.trim(), config: result.config, enabled: true, min_severity: minSeverity })) {
			name = '';
			fields = emptyChannelFields();
		}
	}
</script>

<form class="stack" onsubmit={submit} novalidate autocomplete="off">
	<div class="grid">
		<TextField label={t('ops.channel.name')} placeholder="ops" error={errors.name} bind:value={name} />
		<Field label={t('ops.channel.kind')} for="kind-{uid}">
			<select id="kind-{uid}" bind:value={kind}>
				<option value="telegram">Telegram</option>
				<option value="discord">Discord</option>
				<option value="slack">Slack</option>
			</select>
		</Field>
		<Field label={t('ops.channel.minSeverity')} for="severity-{uid}">
			<select id="severity-{uid}" bind:value={minSeverity}>
				{#each SEVERITIES as severity (severity)}<option value={severity}>{tv('severity', severity)}</option>{/each}
			</select>
		</Field>
		<ChannelConfigFields {kind} bind:fields {errors} />
	</div>
	<p class="small muted">{t('ops.channel.credentialsNote')}</p>
	{#if error}<Notice tone="danger">{error}</Notice>{/if}
	<div><Button type="submit" variant="primary" {busy}>{t('ops.channel.add')}</Button></div>
</form>
