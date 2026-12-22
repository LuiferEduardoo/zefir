import { describe, expect, it } from 'vitest';
import type { CreatedEnrollToken } from './api/types.ts';
import { CP_URL_PLACEHOLDER, emptyEnrollDraft, enrollBody, installCommand, isUsable, tokenMetadata } from './enroll.ts';

const created: CreatedEnrollToken = {
	id: 't1',
	node_name: 'edge-1',
	tags: [],
	created_by: null,
	created_at: 0,
	expires_at: 900_000,
	used_at: null,
	node_id: null,
	token: 'zfe_secret',
	ca_sha256: 'ab12',
	grpc_url: 'https://cp.example.com:8444',
	install_command: 'zefir-agent enroll --cp https://cp.example.com:8444 --token zfe_secret --ca-sha256 ab12',
	note: 'shown once'
};

describe('enrollBody', () => {
	it('sends only what was chosen, the lifetime in seconds', () => {
		expect(enrollBody(emptyEnrollDraft())).toEqual({ body: { ttl_secs: 900 }, errors: {} });
		expect(enrollBody({ name: ' edge-1 ', tags: 'prod arm64', ttlMinutes: '60' })).toEqual({
			body: { name: 'edge-1', tags: ['arm64', 'prod'], ttl_secs: 3600 },
			errors: {}
		});
	});

	it('reports invalid fields', () => {
		const { body, errors } = enrollBody({ name: 'Edge 1', tags: 'ok,-bad', ttlMinutes: '1441' });
		expect(body).toBeNull();
		expect(Object.keys(errors).sort()).toEqual(['name', 'tags', 'ttlMinutes']);
		expect(enrollBody({ name: '', tags: '', ttlMinutes: '0' }).errors.ttlMinutes).toBeDefined();
		expect(enrollBody({ name: '', tags: '', ttlMinutes: '1.5' }).errors.ttlMinutes).toBeDefined();
	});
});

describe('installCommand', () => {
	it("uses the server's command when it knows its address", () => {
		expect(installCommand(created)).toEqual({ command: created.install_command, complete: true });
	});

	it('falls back to a placeholder address', () => {
		const { command, complete } = installCommand({ ...created, grpc_url: null, install_command: null });
		expect(complete).toBe(false);
		expect(command).toBe(`zefir-agent enroll --cp ${CP_URL_PLACEHOLDER} --token zfe_secret --ca-sha256 ab12`);
	});
});

describe('isUsable', () => {
	it('needs an unused, unexpired token', () => {
		expect(isUsable({ used_at: null, expires_at: 10 }, 5)).toBe(true);
		expect(isUsable({ used_at: null, expires_at: 10 }, 10)).toBe(false);
		expect(isUsable({ used_at: 3, expires_at: 10 }, 5)).toBe(false);
	});
});

describe('tokenMetadata', () => {
	it('drops the secret and the install command', () => {
		const metadata = tokenMetadata(created);
		expect(JSON.stringify(metadata)).not.toContain('zfe_secret');
		expect(Object.keys(metadata).sort()).toEqual(
			['created_at', 'created_by', 'expires_at', 'id', 'node_id', 'node_name', 'tags', 'used_at'].sort()
		);
	});
});
