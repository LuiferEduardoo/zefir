// Alert channel configuration built from form fields. The configuration holds
// credentials (bot tokens, webhook URLs): the API never returns it.

import type { ChannelConfig, ChannelKind } from './api/types.ts';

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
		if (!bot_token) errors.botToken = 'The bot token is required.';
		if (!chat_id) errors.chatId = 'The chat id is required.';
		return { config: Object.keys(errors).length ? null : { kind, bot_token, chat_id }, errors };
	}
	const webhook_url = fields.webhookUrl.trim();
	if (!/^https:\/\/\S+$/.test(webhook_url)) errors.webhookUrl = 'Use the https:// webhook URL.';
	return { config: Object.keys(errors).length ? null : { kind, webhook_url }, errors };
}
