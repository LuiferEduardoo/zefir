import { render } from 'svelte/server';
import { afterEach, describe, expect, it } from 'vitest';
import type { Template } from '../../api/types.ts';
import { i18n } from '../../i18n/i18n.svelte.ts';
import CatalogGrid from './CatalogGrid.svelte';

afterEach(() => {
	i18n.locale = 'en';
});

const base: Template = {
	id: 'postgresql',
	name: 'PostgreSQL',
	category: 'database',
	description: { en: 'Relational database.', es: 'Base de datos relacional.' },
	notes: null,
	website: 'https://www.postgresql.org',
	docs: 'https://hub.docker.com/_/postgres',
	logo_url: '/api/v1/templates/postgresql/logo',
	tags: ['sql'],
	needs_domain: false,
	inputs: [],
	secrets: ['password'],
	services: []
};
const wordpress: Template = { ...base, id: 'wordpress', name: 'WordPress', category: 'cms', needs_domain: true };

describe('CatalogGrid', () => {
	it('links a card per template with its category and domain hint', () => {
		const { body } = render(CatalogGrid, { props: { templates: [base, wordpress] } });
		expect(body).toContain('href="/catalog/postgresql"');
		expect(body).toContain('href="/catalog/wordpress"');
		expect(body).toContain('Relational database.');
		expect(body).toContain('Database');
		expect(body).toContain('Needs a domain');
		expect(body).toContain('Internal only');
		expect(body).toContain('src="/api/v1/templates/postgresql/logo"');
		expect(body).toContain('alt=""');
	});

	it('says when nothing matches', () => {
		const { body } = render(CatalogGrid, { props: { templates: [] } });
		expect(body).toContain('No template matches this search.');
	});

	it('shows the description and labels in Spanish', () => {
		i18n.locale = 'es';
		const { body } = render(CatalogGrid, { props: { templates: [base] } });
		expect(body).toContain('Base de datos relacional.');
		expect(body).toContain('Solo interno');
	});
});
