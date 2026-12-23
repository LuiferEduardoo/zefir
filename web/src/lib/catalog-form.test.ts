import { afterEach, describe, expect, it } from 'vitest';
import type { Template } from './api/types.ts';
import { emptyCatalogFields, inputRequired, instantiateBody } from './catalog-form.ts';
import { i18n } from './i18n/i18n.svelte.ts';

afterEach(() => {
	i18n.locale = 'en';
});

const wordpress: Template = {
	id: 'wordpress',
	name: 'WordPress',
	category: 'cms',
	description: { en: 'Blog.', es: 'Blog.' },
	notes: null,
	website: 'https://wordpress.org',
	docs: 'https://hub.docker.com/_/wordpress',
	tags: ['blog'],
	needs_domain: true,
	inputs: [
		{ key: 'admin_email', kind: 'email', label: { en: 'Admin email', es: 'Correo' }, required: true, default: null },
		{ key: 'site_title', kind: 'text', label: { en: 'Title', es: 'Título' }, required: true, default: 'My site' },
		{ key: 'locale', kind: 'text', label: { en: 'Locale', es: 'Idioma' }, required: false, default: null }
	],
	secrets: ['db_password'],
	services: []
};

const redis: Template = { ...wordpress, id: 'redis', name: 'Redis', needs_domain: false, inputs: [] };

describe('emptyCatalogFields', () => {
	it('prefills the display name and the input defaults', () => {
		expect(emptyCatalogFields(wordpress)).toEqual({
			project: '',
			displayName: 'WordPress',
			domain: '',
			node: '',
			inputs: { admin_email: '', site_title: 'My site', locale: '' }
		});
	});

	it('requires inputs only when they have no default', () => {
		expect(wordpress.inputs.map(inputRequired)).toEqual([true, false, false]);
	});
});

describe('instantiateBody', () => {
	it('builds the body, trimming and lowercasing the domain', () => {
		const fields = {
			...emptyCatalogFields(wordpress),
			project: ' blog ',
			domain: ' Blog.Example.com ',
			node: 'edge-1',
			inputs: { admin_email: 'ops@example.com', site_title: 'My site', locale: '' }
		};
		expect(instantiateBody(wordpress, fields)).toEqual({
			body: {
				project: 'blog',
				display_name: 'WordPress',
				domain: 'blog.example.com',
				node: 'edge-1',
				inputs: { admin_email: 'ops@example.com', site_title: 'My site' }
			},
			errors: {}
		});
	});

	it('omits the domain, node, display name and inputs when not needed', () => {
		const fields = { ...emptyCatalogFields(redis), project: 'cache', displayName: '  ', domain: 'ignored.example.com' };
		expect(instantiateBody(redis, fields)).toEqual({ body: { project: 'cache' }, errors: {} });
	});

	it('reports every invalid field', () => {
		const fields = {
			...emptyCatalogFields(wordpress),
			project: 'Bad_Name',
			node: 'Edge 1',
			inputs: { admin_email: 'not-an-email', site_title: '', locale: '' }
		};
		const { body, errors } = instantiateBody(wordpress, fields);
		expect(body).toBeNull();
		expect(Object.keys(errors).sort()).toEqual(['domain', 'inputs', 'node', 'project']);
		expect(errors.domain).toBe('This template needs a domain.');
		expect(errors.inputs).toEqual({ admin_email: 'Enter an email address.' });
	});

	it('requires the required inputs without a default', () => {
		const fields = { ...emptyCatalogFields(wordpress), project: 'blog', domain: 'blog.example.com' };
		expect(instantiateBody(wordpress, fields).errors).toEqual({ inputs: { admin_email: 'Required.' } });
	});

	it('refuses a domain with a scheme or a path', () => {
		for (const domain of ['https://blog.example.com', 'blog.example.com/x', 'localhost']) {
			const fields = {
				...emptyCatalogFields(wordpress),
				project: 'blog',
				domain,
				inputs: { admin_email: 'a@b.co', site_title: 'x', locale: '' }
			};
			expect(instantiateBody(wordpress, fields).errors.domain, domain).toBeDefined();
		}
	});

	it('speaks the current language', () => {
		i18n.locale = 'es';
		const { errors } = instantiateBody(wordpress, { ...emptyCatalogFields(wordpress), project: 'blog' });
		expect(errors.domain).toBe('Esta plantilla requiere un dominio.');
		expect(errors.inputs?.admin_email).toBe('Obligatorio.');
	});
});
