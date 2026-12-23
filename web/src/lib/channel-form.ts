// Alert channel configuration built from form fields. The configuration holds
// credentials (bot tokens, webhook URLs): the API never returns it.

import type { ChannelConfig, ChannelKind } from './api/types.ts';
import { t } from './i18n/i18n.svelte.ts';

export interface ChannelFields {
	botToken: string;
	chatId: string;
	webhookUrl: string;
}

export const emptyChannelFields = (): ChannelFields => ({ botToken: '', chatId: '', webhookUrl: '' });

export function buildChannelConfig(
	kind: ChannelKind,
	fields: ChannelFields
): { config: ChannelConfig | null; errors: Record<string, string> } {
	const errors: Record<string, string> = {};
	if (kind === 'telegram') {
		const bot_token = fields.botToken.trim();
		const chat_id = fields.chatId.trim();
		if (!bot_token) errors.botToken = t('ops.channel.botTokenRequired');
		if (!chat_id) errors.chatId = t('ops.channel.chatIdRequired');
		return { config: Object.keys(errors).length ? null : { kind, bot_token, chat_id }, errors };
	}
	const webhook_url = fields.webhookUrl.trim();
	if (!/^https:\/\/\S+$/.test(webhook_url)) errors.webhookUrl = t('ops.channel.webhookUrlInvalid');
	return { config: Object.keys(errors).length ? null : { kind, webhook_url }, errors };
}
