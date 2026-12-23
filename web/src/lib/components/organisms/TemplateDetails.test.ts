import { render } from 'svelte/server';
import { afterEach, describe, expect, it } from 'vitest';
import type { Template } from '../../api/types.ts';
import { i18n } from '../../i18n/i18n.svelte.ts';
import TemplateDetails from './TemplateDetails.svelte';

afterEach(() => {
	i18n.locale = 'en';
});

const template: Template = {
	id: 'wordpress',
	name: 'WordPress',
	category: 'cms',
	description: { en: 'The blogging platform.', es: 'La plataforma de blogs.' },
	notes: { en: 'The first sign-up becomes admin.', es: 'El primer registro es administrador.' },
	website: 'https://wordpress.org',
	docs: 'https://hub.docker.com/_/wordpress',
	logo_url: '/api/v1/templates/wordpress/logo',
	tags: ['blog', 'php'],
	needs_domain: true,
	inputs: [],
	secrets: ['db_password', 'db_root_password'],
	services: [
		{ name: 'db', image: 'mysql:8.4.13', port: 3306, public: false, depends_on: [], connection: 'mysql' },
		{ name: 'web', image: 'wordpress:7.2.0', port: 80, public: true, depends_on: ['db'], connection: null }
	]
};

describe('TemplateDetails', () => {
	it('shows the description, notes, links, services and generated secrets', () => {
		const { body } = render(TemplateDetails, { props: { template } });
		expect(body).toContain('The blogging platform.');
		expect(body).toContain('The first sign-up becomes admin.');
		expect(body).toContain('href="https://wordpress.org"');
		expect(body).toContain('href="https://hub.docker.com/_/wordpress"');
		expect(body).toContain('mysql:8.4.13');
		expect(body).toContain('public (the domain)');
		expect(body).toContain('internal');
		expect(body).toContain('db_password, db_root_password');
		expect(body).toContain('src="/api/v1/templates/wordpress/logo"');
	});

	it('uses the Spanish texts of the template', () => {
		i18n.locale = 'es';
		const { body } = render(TemplateDetails, { props: { template } });
		expect(body).toContain('La plataforma de blogs.');
		expect(body).toContain('El primer registro es administrador.');
		expect(body).toContain('Depende de');
	});
});
