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

	it('marks existing variables as write-only', () => {
		const draft = { ...emptyDraft(), env: [{ key: 'RUST_LOG', value: '', existing: true }] };
		const { body } = render(ServiceForm, {
			props: { draft, mode: 'update', errors: {}, busy: false, error: null, onSubmit: noop }
		});
		expect(body).toContain('(unchanged)');
		expect(body).toContain('RUST_LOG');
	});
});
