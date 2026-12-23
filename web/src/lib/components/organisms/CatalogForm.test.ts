import { render } from 'svelte/server';
import { describe, expect, it } from 'vitest';
import type { Template } from '../../api/types.ts';
import { emptyCatalogFields } from '../../catalog-form.ts';
import CatalogForm from './CatalogForm.svelte';

const template: Template = {
	id: 'n8n',
	name: 'n8n',
	category: 'automation',
	description: { en: 'Workflows.', es: 'Flujos.' },
	notes: null,
	website: 'https://n8n.io',
	docs: 'https://docs.n8n.io',
	tags: [],
	needs_domain: true,
	inputs: [
		{ key: 'admin_email', kind: 'email', label: { en: 'Admin email', es: 'Correo' }, required: true, default: null },
		{ key: 'timezone', kind: 'text', label: { en: 'Time zone', es: 'Zona horaria' }, required: true, default: 'UTC' }
	],
	secrets: [],
	services: []
};

const props = (over: Record<string, unknown> = {}) => ({
	template,
	fields: emptyCatalogFields(template),
	errors: {},
	nodes: [],
	busy: false,
	error: null,
	onSubmit: () => {},
	...over
});

describe('CatalogForm', () => {
	it('prefills the display name and defaults, with a domain and one field per input', () => {
		const { body } = render(CatalogForm, { props: props() });
		expect(body).toContain('value="n8n"');
		expect(body).toContain('value="UTC"');
		expect(body).toContain('Domain');
		expect(body).toMatch(/<input[^>]*type="email"/);
		expect(body).toContain('Admin email');
		expect(body).toContain('Create and deploy');
	});

	it('asks for no domain when the template has no public service', () => {
		const { body } = render(CatalogForm, { props: props({ template: { ...template, needs_domain: false } }) });
		expect(body).not.toContain('app.example.com');
	});

	it('offers a node picker only with several nodes', () => {
		expect(render(CatalogForm, { props: props({ nodes: ['local'] }) }).body).not.toContain('<select');
		const { body } = render(CatalogForm, { props: props({ nodes: ['local', 'edge-1'] }) });
		expect(body).toContain('<select');
		expect(body).toContain('Default node');
		expect(body).toContain('edge-1');
	});

	it('shows field and server errors', () => {
		const { body } = render(CatalogForm, {
			props: props({
				errors: { project: 'Name required.', inputs: { admin_email: 'Enter an email address.' } },
				error: 'project blog already exists'
			})
		});
		expect(body).toContain('Name required.');
		expect(body).toContain('Enter an email address.');
		expect(body).toContain('project blog already exists');
	});
});
