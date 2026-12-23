import { render } from 'svelte/server';
import { afterEach, describe, expect, it } from 'vitest';
import { i18n } from '../../i18n/i18n.svelte.ts';
import { status } from '../../updates-fixture.ts';
import UpdateSummary from './UpdateSummary.svelte';

afterEach(() => {
	i18n.locale = 'en';
});

const props = (overrides = {}, admin = true) => ({
	status: status(overrides),
	admin,
	onCheck: () => {},
	onApply: () => {}
});

describe('UpdateSummary', () => {
	it('shows versions, the actions and the release notes as text', () => {
		const { body } = render(UpdateSummary, {
			props: props({ latest: { ...status().latest!, notes: '<script>alert(1)</script> **bold**' } })
		});
		expect(body).toContain('0.2.0');
		expect(body).toContain('0.3.0');
		expect(body).toContain('Update available');
		expect(body).toContain('Check now');
		expect(body).toContain('Apply now');
		expect(body).not.toContain('<script>alert(1)</script>');
		expect(body).toContain('&lt;script>alert(1)&lt;/script> **bold**');
		expect(body).toContain('Open the release on GitHub');
	});

	it('hides the actions without the admin scope', () => {
		const { body } = render(UpdateSummary, { props: props({}, false) });
		expect(body).not.toContain('Check now');
		expect(body).not.toContain('Apply now');
	});

	it('explains why it cannot apply', () => {
		const missing = render(UpdateSummary, { props: props({ updater_installed: false }) }).body;
		expect(missing).toContain('The updater is not installed');
		expect(missing).not.toContain('Apply now');
		const major = render(UpdateSummary, {
			props: props({ status: 'major_upgrade', available: false })
		}).body;
		expect(major).toContain('A new major version is never applied from Zefir');
		const pending = render(UpdateSummary, {
			props: props({ request: { version: '0.3.0', requested_at: 1 } })
		}).body;
		expect(pending).toContain('Update to 0.3.0 in progress');
		expect(pending).not.toContain('Apply now');
	});

	it('shows the last run and offers to update lagging nodes', () => {
		const { body } = render(UpdateSummary, {
			props: props({
				status: 'up_to_date',
				available: false,
				last_run: {
					id: '1',
					from: '0.1.0',
					to: '0.2.0',
					phase: 'rolled_back',
					error: 'the services did not become healthy within 120 s',
					started_at: 0,
					updated_at: 0
				},
				agents: [{ node: 'edge-1', version: '0.1.0', state: 'behind', error: null }]
			})
		});
		expect(body).toContain('0.1.0 → 0.2.0');
		expect(body).toContain('Rolled back');
		expect(body).toContain('did not become healthy');
		expect(body).toContain('Update the nodes');
	});

	it('speaks Spanish', () => {
		i18n.locale = 'es';
		const { body } = render(UpdateSummary, { props: props() });
		expect(body).toContain('Actualización disponible');
		expect(body).toContain('Aplicar ahora');
		expect(body).toContain('Notas de la versión');
	});
});
