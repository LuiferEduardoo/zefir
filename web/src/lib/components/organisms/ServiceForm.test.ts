import { render } from 'svelte/server';
import { describe, expect, it } from 'vitest';
import { emptyDraft } from '../../service-form.ts';
import { i18n } from '../../i18n/i18n.svelte.ts';
import ServiceForm from './ServiceForm.svelte';

const noop = () => {};

describe('ServiceForm', () => {
	it('asks for a name only when creating', () => {
		const create = render(ServiceForm, {
			props: { draft: emptyDraft(), mode: 'create', errors: {}, busy: false, error: null, onSubmit: noop }
		}).body;
		const update = render(ServiceForm, {
			props: { draft: emptyDraft(), mode: 'update', errors: {}, busy: false, error: null, onSubmit: noop }
		}).body;
		expect(create).toContain('>Name<');
		expect(create).toContain('Create service');
		expect(update).not.toContain('>Name<');
		expect(update).toContain('Save changes');
	});

	it('offers the placement, with suggestions for one node', () => {
		const draft = { ...emptyDraft(), placement: { kind: 'node' as const, node: 'edge-1', tags: '' } };
		const { body } = render(ServiceForm, {
			props: {
				draft,
				mode: 'update',
				errors: { placement: 'bad node' },
				busy: false,
				error: null,
				onSubmit: noop,
				nodeNames: ['edge-1', 'edge-2']
			}
		});
		expect(body).toContain('Placement');
		expect(body).toContain('Nodes with tags');
		expect(body).toContain('<option value="edge-2">');
		expect(body).toContain('bad node');
		expect(render(ServiceForm, {
			props: { draft: emptyDraft(), mode: 'create', errors: {}, busy: false, error: null, onSubmit: noop }
		}).body).toContain('the only node');
	});

	it('marks existing variables as write-only', () => {
		const draft = { ...emptyDraft(), env: [{ key: 'RUST_LOG', value: '', existing: true }] };
		const { body } = render(ServiceForm, {
			props: { draft, mode: 'update', errors: {}, busy: false, error: null, onSubmit: noop }
		});
		expect(body).toContain('(unchanged)');
		expect(body).toContain('RUST_LOG');
	});

	it('previews the arguments of a one-line migration command', () => {
		const draft = { ...emptyDraft(), migrateCmd: 'npm run migrations:run:prod' };
		const { body } = render(ServiceForm, {
			props: { draft, mode: 'create', errors: {}, busy: false, error: null, onSubmit: noop }
		});
		expect(body).toContain('3 arguments:');
		expect(body).toMatch(/<li class="chip mono[^"]*program[^"]*"[^>]*>npm<\/li>/);
		expect(body).toContain('>migrations:run:prod</li>');
		expect(body).toContain('Container command');
	});
});

describe('ServiceForm with GitHub sources', () => {
	const github = {
		installations: [{ id: 42, appId: 'a1', label: 'acme', suspended: false }],
		repositories: [{ id: 7, full_name: 'acme/web', default_branch: 'main', private: true }],
		branches: ['main', 'dev'],
		loadingRepositories: false,
		loadingBranches: false,
		error: null,
		onInstallation: noop,
		onRepository: noop
	};

	it('hides the source selector when GitHub sources are unavailable', () => {
		const { body } = render(ServiceForm, {
			props: { draft: emptyDraft(), mode: 'create', errors: {}, busy: false, error: null, onSubmit: noop }
		});
		expect(body).not.toContain('GitHub repository');
	});

	it('shows the GitHub fields and makes the image optional', () => {
		const draft = emptyDraft('github');
		draft.source = { ...draft.source, installationId: 42, appId: 'a1', repository: 'acme/web', repositoryId: 7, branch: 'main' };
		const { body } = render(ServiceForm, {
			props: { draft, mode: 'create', errors: { 'source.branch': 'Choose a branch.' }, busy: false, error: null, onSubmit: noop, github }
		});
		expect(body).toContain('GitHub repository');
		expect(body).toContain('>Installation<');
		expect(body).toContain('acme/web (private)');
		expect(body).toContain('<option value="dev">');
		expect(body).toContain('placeholder="Dockerfile"');
		expect(body).toContain('Build arguments');
		expect(body).toContain('Build secrets');
		expect(body).toContain('Deploy on push');
		expect(body).toContain('Choose a branch.');
		expect(body).toContain('Optional: zefir-build/');
	});

	it('shows the image fields only, with the selector, for an image service', () => {
		const { body } = render(ServiceForm, {
			props: { draft: emptyDraft(), mode: 'create', errors: {}, busy: false, error: null, onSubmit: noop, github }
		});
		expect(body).toContain('GitHub repository');
		expect(body).not.toContain('>Installation<');
		expect(body).toContain('Default image for deployments.');
	});

	it('speaks Spanish', () => {
		i18n.locale = 'es';
		const { body } = render(ServiceForm, {
			props: { draft: emptyDraft('github'), mode: 'create', errors: {}, busy: false, error: null, onSubmit: noop, github }
		});
		i18n.locale = 'en';
		expect(body).toContain('Repositorio de GitHub');
		expect(body).toContain('Contexto de construcción');
		expect(body).toContain('Desplegar con cada push');
	});
});
