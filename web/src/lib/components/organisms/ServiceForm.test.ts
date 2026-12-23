import { render } from 'svelte/server';
import { describe, expect, it } from 'vitest';
import { emptyDraft } from '../../service-form.ts';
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
