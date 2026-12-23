import { render } from 'svelte/server';
import { describe, expect, it } from 'vitest';
import type { RegistryCredential } from '../../api/types.ts';
import RegistryList from './RegistryList.svelte';

const credential = (host: string, username: string): RegistryCredential => ({
	host,
	username,
	created_at: 0,
	updated_at: 1734567890000
});

describe('RegistryList', () => {
	it('shows host and username, never a password, even if one leaks into the data', () => {
		const leaked = { ...credential('ghcr.io', 'acme-bot'), password: 'ghp_topsecret' } as RegistryCredential;
		const { body } = render(RegistryList, {
			props: { credentials: [leaked, credential('docker.io', 'acme')], onRemove: () => {} }
		});
		expect(body).toContain('ghcr.io');
		expect(body).toContain('acme-bot');
		expect(body).toContain('docker.io');
		expect(body).not.toContain('ghp_topsecret');
		expect(body).not.toContain('Password');
	});

	it('asks for confirmation before removing', () => {
		const { body } = render(RegistryList, {
			props: { credentials: [credential('ghcr.io', 'acme-bot')], onRemove: () => {} }
		});
		// Only the first step of the ConfirmButton is rendered: the question
		// appears after the first click.
		expect(body.match(/>Remove</g)?.length).toBe(1);
		expect(body).not.toContain('Remove the credential for ghcr.io?');
		expect(body).not.toContain('Cancel');
	});

	it('says when there is no credential', () => {
		const { body } = render(RegistryList, { props: { credentials: [], onRemove: () => {} } });
		expect(body).toContain('No registry credentials');
	});
});
