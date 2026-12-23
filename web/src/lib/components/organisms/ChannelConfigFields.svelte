<script lang="ts">
	import type { ChannelKind } from '../../api/types.ts';
	import type { ChannelFields } from '../../channel-form.ts';
	import { t } from '../../i18n/i18n.svelte.ts';
	import TextField from '../molecules/TextField.svelte';

	interface Props {
		kind: ChannelKind;
		fields: ChannelFields;
		errors: Record<string, string>;
	}

	let { kind, fields = $bindable(), errors }: Props = $props();
</script>

{#if kind === 'telegram'}
	<TextField
		label={t('ops.channel.botToken')}
		type="password"
		autocomplete="off"
		error={errors.botToken}
		bind:value={fields.botToken}
	/>
	<TextField label={t('ops.channel.chatId')} placeholder="-1001234567890" error={errors.chatId} bind:value={fields.chatId} />
{:else}
	<TextField
		label={t('ops.channel.webhookUrl')}
		type="password"
		autocomplete="off"
		placeholder="https://…"
		error={errors.webhookUrl}
		bind:value={fields.webhookUrl}
	/>
{/if}
