import { render } from 'svelte/server';
import { afterEach, describe, expect, it } from 'vitest';
import { i18n } from '../../i18n/i18n.svelte.ts';
import { status } from '../../updates-fixture.ts';
import UpdateBanner from './UpdateBanner.svelte';

afterEach(() => {
	i18n.locale = 'en';
});

describe('UpdateBanner', () => {
	it('announces an available release with a link to the updates page', () => {
		const { body } = render(UpdateBanner, { props: { status: status() } });
		expect(body).toContain('Zefir 0.3.0 is available.');
		expect(body).toContain('href="/settings/updates"');
	});

	it('says nothing when up to date', () => {
		const { body } = render(UpdateBanner, {
			props: { status: status({ status: 'up_to_date', available: false }) }
		});
		expect(body).not.toContain('available');
	});

	it('speaks Spanish', () => {
		i18n.locale = 'es';
		const { body } = render(UpdateBanner, { props: { status: status() } });
		expect(body).toContain('Zefir 0.3.0 está disponible.');
		expect(body).toContain('Ver actualizaciones');
	});
});
