<script lang="ts">
	import { SEVERITIES, type AlertChannel, type ChannelConfig, type Severity } from '../../api/types.ts';
	import { buildChannelConfig, emptyChannelFields } from '../../channel-form.ts';
	import { t, tv } from '../../i18n/i18n.svelte.ts';
	import Badge from '../atoms/Badge.svelte';
	import Button from '../atoms/Button.svelte';
	import ConfirmButton from '../molecules/ConfirmButton.svelte';
	import ChannelConfigFields from './ChannelConfigFields.svelte';

	interface Props {
		channels: readonly AlertChannel[];
		busyId: string | null;
		/** Shows the channels without the controls that change or test them. */
		readonly?: boolean;
		onToggle: (channel: AlertChannel) => void;
		onSeverity: (channel: AlertChannel, severity: Severity) => void;
		onReplaceConfig: (channel: AlertChannel, config: ChannelConfig) => Promise<boolean>;
		onTest: (channel: AlertChannel) => void;
		onDelete: (channel: AlertChannel) => void;
	}

	let { channels, busyId, readonly = false, onToggle, onSeverity, onReplaceConfig, onTest, onDelete }: Props = $props();

	let replacing = $state<string | null>(null);
	let fields = $state(emptyChannelFields());
	let errors = $state<Record<string, string>>({});

	async function replace(channel: AlertChannel) {
		const result = buildChannelConfig(channel.kind, fields);
		errors = result.errors;
		if (!result.config) return;
		if (await onReplaceConfig(channel, result.config)) {
			replacing = null;
			fields = emptyChannelFields();
		}
	}
</script>

{#if channels.length === 0}
	<p class="muted small">{t('ops.channel.empty')}</p>
{:else}
	<ul>
		{#each channels as channel (channel.id)}
			<li class="stack">
				<div class="head">
					<div class="row">
						<strong>{channel.name}</strong>
						<Badge>{channel.kind}</Badge>
						<Badge tone={channel.enabled ? 'success' : 'neutral'}>{channel.enabled ? t('ops.channel.enabled') : t('ops.channel.disabled')}</Badge>
						<span class="small muted break">{channel.target}</span>
					</div>
					{#if readonly}
						<span class="small">{t('ops.channel.minSeverityShort')} {tv('severity', channel.min_severity)}</span>
					{:else}
						<div class="row">
							<label class="small row">
								{t('ops.channel.minSeverityShort')}
								<select
									value={channel.min_severity}
									disabled={busyId === channel.id}
									onchange={(e) => onSeverity(channel, e.currentTarget.value as Severity)}
								>
									{#each SEVERITIES as severity (severity)}<option value={severity}>{tv('severity', severity)}</option>{/each}
								</select>
							</label>
							<Button size="sm" busy={busyId === channel.id} onclick={() => onTest(channel)}>{t('ops.channel.sendTest')}</Button>
							<Button size="sm" onclick={() => onToggle(channel)} disabled={busyId === channel.id}>
								{channel.enabled ? t('ops.channel.disable') : t('ops.channel.enable')}
							</Button>
							<Button
								size="sm"
								variant="ghost"
								onclick={() => {
									replacing = replacing === channel.id ? null : channel.id;
									fields = emptyChannelFields();
									errors = {};
								}}>{t('ops.channel.replaceCredentials')}</Button
							>
							<ConfirmButton
								size="sm"
								question={t('ops.channel.deleteQuestion', { name: channel.name })}
								confirmLabel={t('common.delete')}
								onConfirm={() => onDelete(channel)}
							>
								{t('common.delete')}
							</ConfirmButton>
						</div>
					{/if}
				</div>
				{#if replacing === channel.id}
					<form
						class="grid"
						autocomplete="off"
						onsubmit={(e) => {
							e.preventDefault();
							void replace(channel);
						}}
					>
						<ChannelConfigFields kind={channel.kind} bind:fields {errors} />
						<div class="row end"><Button type="submit" variant="primary" busy={busyId === channel.id}>{t('ops.channel.saveCredentials')}</Button></div>
					</form>
				{/if}
			</li>
		{/each}
	</ul>
{/if}

<style>
	ul {
		list-style: none;
		margin: 0;
		padding: 0;
	}
	li {
		padding: 0.75rem 0;
		border-bottom: 1px solid var(--border);
		gap: 0.6rem;
	}
	li:last-child {
		border-bottom: none;
	}
	.head {
		display: flex;
		flex-wrap: wrap;
		justify-content: space-between;
		gap: 0.5rem;
	}
	select {
		width: auto;
		padding: 0.15rem 0.4rem;
	}
	.end {
		align-self: end;
	}
</style>
