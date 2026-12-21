import { describe, expect, it } from 'vitest';
import { buildChannelConfig, emptyChannelFields } from './channel-form.ts';

describe('buildChannelConfig', () => {
	it('builds each kind', () => {
		expect(buildChannelConfig('telegram', { ...emptyChannelFields(), botToken: ' t ', chatId: '-100' }).config).toEqual({
			kind: 'telegram',
			bot_token: 't',
			chat_id: '-100'
		});
		expect(
			buildChannelConfig('slack', { ...emptyChannelFields(), webhookUrl: 'https://hooks.slack.com/services/x' }).config
		).toEqual({ kind: 'slack', webhook_url: 'https://hooks.slack.com/services/x' });
	});

	it('reports missing fields', () => {
		expect(Object.keys(buildChannelConfig('telegram', emptyChannelFields()).errors)).toEqual(['botToken', 'chatId']);
		expect(buildChannelConfig('discord', { ...emptyChannelFields(), webhookUrl: 'http://x' }).config).toBeNull();
	});
});
