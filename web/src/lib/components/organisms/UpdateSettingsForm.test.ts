import { render } from 'svelte/server';
import { afterEach, describe, expect, it } from 'vitest';
import { i18n } from '../../i18n/i18n.svelte.ts';
import UpdateSettingsForm from './UpdateSettingsForm.svelte';

afterEach(() => {
	i18n.locale = 'en';
});

const props = {
	settings: { mode: 'automatic' as const, window: { start: '22:00', end: '02:00' } },
	busy: false,
	error: null,
	onSubmit: () => {}
};

describe('UpdateSettingsForm', () => {
	it('starts from the saved settings', () => {
		const { body } = render(UpdateSettingsForm, { props });
		expect(body).toMatch(/value="automatic"[^>]*checked/);
		expect(body).toContain('value="22:00"');
		expect(body).toContain('value="02:00"');
		expect(body).toContain('Apply new releases inside the maintenance window.');
		expect(body).toContain('Window start (UTC)');
	});

	it('speaks Spanish', () => {
		i18n.locale = 'es';
		const { body } = render(UpdateSettingsForm, { props });
		expect(body).toContain('Automático');
		expect(body).toContain('Guardar ajustes');
	});
});
