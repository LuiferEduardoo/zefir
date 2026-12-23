import { render } from 'svelte/server';
import { afterEach, describe, expect, it } from 'vitest';
import type { GithubApp } from '../../api/types.ts';
import { i18n } from '../../i18n/i18n.svelte.ts';
import GitSourcesList from './GitSourcesList.svelte';

afterEach(() => {
	i18n.locale = 'en';
});

const noop = () => {};

const app = (installations: GithubApp['installations']): GithubApp => ({
	id: 'a1',
	app_id: 123,
	slug: 'zefir-example',
	name: 'Zefir example.com',
	owner: 'acme',
	html_url: 'https://github.com/apps/zefir-example',
	created_at: 0,
	installations
});

const installed = app([
	{ id: 1, account: 'acme', account_type: 'Organization', repository_selection: 'selected', suspended: true, updated_at: 1734567890000 },
	{ id: 2, account: 'ada', account_type: 'User', repository_selection: 'all', suspended: false, updated_at: 1734567890000 }
]);

const props = (apps: GithubApp[]) => ({ apps, onInstall: noop, onSync: noop, onRemove: noop });

describe('GitSourcesList', () => {
	it('shows each App with its installations', () => {
		const { body } = render(GitSourcesList, { props: props([installed]) });
		expect(body).toContain('Zefir example.com');
		expect(body).toContain('href="https://github.com/apps/zefir-example"');
		expect(body).toContain('Owned by acme');
		expect(body).toContain('Organization');
		expect(body).toContain('Selected repositories');
		expect(body).toContain('All repositories');
		expect(body).toContain('Suspended');
		expect(body).toContain('Configure on GitHub');
		expect(body).toContain('>Sync<');
		// The removal is confirmed first.
		expect(body).not.toContain('Remove the App');
	});

	it('offers Install for an App not installed yet', () => {
		const { body } = render(GitSourcesList, { props: props([app([])]) });
		expect(body).toContain('>Install<');
		expect(body).toContain('Not installed on any account yet');
		expect(body).not.toContain('Configure on GitHub');
	});

	it('says when no App is connected', () => {
		expect(render(GitSourcesList, { props: props([]) }).body).toContain('No GitHub App connected yet.');
	});
});

describe('GitSourcesList in Spanish', () => {
	it('translates the buttons, the columns and the API values', () => {
		i18n.locale = 'es';
		const { body } = render(GitSourcesList, { props: props([installed]) });
		expect(body).toContain('Configurar en GitHub');
		expect(body).toContain('Sincronizar');
		expect(body).toContain('>Cuenta<');
		expect(body).toContain('Organización');
		expect(body).toContain('Repositorios seleccionados');
		expect(body).toContain('Suspendida');
		expect(render(GitSourcesList, { props: props([app([])]) }).body).toContain('>Instalar<');
	});
});
