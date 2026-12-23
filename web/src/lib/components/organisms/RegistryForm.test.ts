import { render } from 'svelte/server';
import { describe, expect, it } from 'vitest';
import RegistryForm from './RegistryForm.svelte';

const onSubmit = async () => true;

describe('RegistryForm', () => {
	it('renders a write-only, empty password field', () => {
		const { body } = render(RegistryForm, { props: { hosts: [], busy: false, error: null, onSubmit } });
		const input = body.match(/<input[^>]*type="password"[^>]*>/)?.[0];
		expect(input).toBeDefined();
		expect(input).toContain('autocomplete="new-password"');
		expect(input).not.toMatch(/value="[^"]+"/);
		expect(body).toContain('Save credential');
	});

	it('shows the server error', () => {
		const { body } = render(RegistryForm, {
			props: { hosts: ['ghcr.io'], busy: false, error: 'Invalid registry host.', onSubmit }
		});
		expect(body).toContain('Invalid registry host.');
	});
});
