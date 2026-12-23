import { describe, expect, it } from 'vitest';
import type { RegistryCredential } from './api/types.ts';
import {
	emptyRegistryFields,
	normalizeRegistryHost,
	registryRequest,
	type RegistryRequest,
	submitRegistryForm,
	upsertCredential
} from './registry-form.ts';

describe('normalizeRegistryHost', () => {
	it('mirrors the server normalization', () => {
		expect(normalizeRegistryHost(' GHCR.io ')).toBe('ghcr.io');
		expect(normalizeRegistryHost('https://ghcr.io/acme/app')).toBe('ghcr.io');
		expect(normalizeRegistryHost('registry.example.com:5000')).toBe('registry.example.com:5000');
		expect(normalizeRegistryHost('index.docker.io')).toBe('docker.io');
		expect(normalizeRegistryHost('https://registry-1.docker.io/v2/')).toBe('docker.io');
		expect(normalizeRegistryHost('registry.hub.docker.com')).toBe('docker.io');
		expect(normalizeRegistryHost('')).toBe('');
	});
});

describe('registryRequest', () => {
	it('builds the request with the normalized host and the password as typed', () => {
		const { request, errors } = registryRequest({
			host: 'https://GHCR.io/acme',
			username: ' acme-bot ',
			password: ' ghp_secret '
		});
		expect(errors).toEqual({});
		expect(request).toEqual({ host: 'ghcr.io', body: { username: 'acme-bot', password: ' ghp_secret ' } });
	});

	it('reports every missing field', () => {
		const { request, errors } = registryRequest(emptyRegistryFields());
		expect(request).toBeNull();
		expect(Object.keys(errors)).toEqual(['host', 'username', 'password']);
	});

	it('rejects malformed hosts', () => {
		for (const host of ['ghcr io', '-bad.example', 'bad_.example', 'ghcr.io:port']) {
			expect(registryRequest({ host, username: 'u', password: 'p' }).errors.host).toBeDefined();
		}
		expect(registryRequest({ host: 'localhost:5000', username: 'u', password: 'p' }).request?.host).toBe('localhost:5000');
		expect(registryRequest({ host: '[::1]:5000', username: 'u', password: 'p' }).request?.host).toBe('[::1]:5000');
	});
});

describe('submitRegistryForm', () => {
	const fields = { host: 'ghcr.io', username: 'acme-bot', password: 'ghp_x' };

	it('calls back with the values and clears the form once saved', async () => {
		const calls: RegistryRequest[] = [];
		const next = await submitRegistryForm(fields, async (request) => {
			calls.push(request);
			return true;
		});
		expect(calls).toEqual([{ host: 'ghcr.io', body: { username: 'acme-bot', password: 'ghp_x' } }]);
		expect(next.fields).toEqual(emptyRegistryFields());
	});

	it('clears only the password when saving fails', async () => {
		const next = await submitRegistryForm(fields, async () => false);
		expect(next.fields).toEqual({ host: 'ghcr.io', username: 'acme-bot', password: '' });
	});

	it('does not call back with an invalid form and keeps what was typed', async () => {
		let called = false;
		const invalid = { host: '', username: 'acme-bot', password: 'ghp_x' };
		const next = await submitRegistryForm(invalid, async () => (called = true));
		expect(called).toBe(false);
		expect(next.fields).toEqual(invalid);
		expect(next.errors.host).toBeDefined();
	});
});

describe('upsertCredential', () => {
	const cred = (host: string, updated_at = 0): RegistryCredential => ({
		host,
		username: 'u',
		created_at: 0,
		updated_at
	});

	it('adds and replaces by host, keeping the list sorted', () => {
		const list = [cred('docker.io'), cred('quay.io')];
		expect(upsertCredential(list, cred('ghcr.io')).map((c) => c.host)).toEqual(['docker.io', 'ghcr.io', 'quay.io']);
		const replaced = upsertCredential(list, cred('quay.io', 5));
		expect(replaced).toHaveLength(2);
		expect(replaced[1].updated_at).toBe(5);
	});
});
