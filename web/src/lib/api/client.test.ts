import { afterEach, describe, expect, it, vi } from 'vitest';
import { i18n } from '../i18n/i18n.svelte.ts';
import {
	ApiError,
	buildUrl,
	createClient,
	errorFromResponse,
	errorMessage,
	isUnavailable,
	parseRetryAfter
} from './client.ts';

interface Call {
	url: string;
	init: RequestInit;
}

function fakeFetch(response: () => Response) {
	const calls: Call[] = [];
	const fn = vi.fn(async (url: string | URL | Request, init?: RequestInit) => {
		calls.push({ url: String(url), init: init ?? {} });
		return response();
	});
	return { fetch: fn as unknown as typeof fetch, calls };
}

const json = (status: number, body: unknown, headers: Record<string, string> = {}) =>
	new Response(JSON.stringify(body), {
		status,
		headers: { 'Content-Type': 'application/json', ...headers }
	});

const headersOf = (call: Call) => call.init.headers as Record<string, string>;

describe('buildUrl', () => {
	it('skips empty query values', () => {
		expect(buildUrl('/api/v1', '/alerts', { limit: 50, before: undefined, open: '', x: null })).toBe(
			'/api/v1/alerts?limit=50'
		);
	});

	it('appends to an existing query string', () => {
		expect(buildUrl('/b', '/p?a=1', { b: true })).toBe('/b/p?a=1&b=true');
	});
});

describe('parseRetryAfter', () => {
	it('reads delta seconds', () => {
		expect(parseRetryAfter('17')).toBe(17);
	});

	it('reads an HTTP date relative to now', () => {
		const now = Date.parse('2026-01-01T00:00:00Z');
		expect(parseRetryAfter('Thu, 01 Jan 2026 00:00:30 GMT', now)).toBe(30);
		expect(parseRetryAfter('Wed, 31 Dec 2025 23:00:00 GMT', now)).toBe(0);
	});

	it('ignores missing or invalid values', () => {
		expect(parseRetryAfter(null)).toBeNull();
		expect(parseRetryAfter('  ')).toBeNull();
		expect(parseRetryAfter('soon')).toBeNull();
	});
});

describe('createClient', () => {
	it('sends the CSRF token on mutating requests only', async () => {
		const { fetch, calls } = fakeFetch(() => json(200, {}));
		const client = createClient({ fetch, getCsrfToken: () => 'csrf-1' });

		await client.request('GET', '/projects');
		await client.request('POST', '/projects', { body: { name: 'shop' } });
		await client.request('PUT', '/x');
		await client.request('PATCH', '/x');
		await client.request('DELETE', '/x');

		expect(headersOf(calls[0])['X-CSRF-Token']).toBeUndefined();
		for (const call of calls.slice(1)) expect(headersOf(call)['X-CSRF-Token']).toBe('csrf-1');
	});

	it('sends JSON bodies with the same-origin credentials', async () => {
		const { fetch, calls } = fakeFetch(() => json(201, { id: '1' }));
		const client = createClient({ fetch });

		const result = await client.request<{ id: string }>('POST', '/projects', { body: { name: 'shop' } });

		expect(result).toEqual({ id: '1' });
		expect(calls[0].url).toBe('/api/v1/projects');
		expect(calls[0].init.credentials).toBe('same-origin');
		expect(calls[0].init.body).toBe('{"name":"shop"}');
		expect(headersOf(calls[0])['Content-Type']).toBe('application/json');
	});

	it('returns undefined for 204', async () => {
		const { fetch } = fakeFetch(() => new Response(null, { status: 204 }));
		await expect(createClient({ fetch }).request('DELETE', '/x')).resolves.toBeUndefined();
	});

	it('turns error bodies into ApiError with the server message', async () => {
		const { fetch } = fakeFetch(() => json(409, { error: 'a deployment is already running' }));
		const error = await createClient({ fetch })
			.request('POST', '/x')
			.catch((e: unknown) => e);

		expect(error).toBeInstanceOf(ApiError);
		expect((error as ApiError).status).toBe(409);
		expect(errorMessage(error)).toBe('a deployment is already running');
	});

	it('falls back to a default message for non-JSON errors', async () => {
		const { fetch } = fakeFetch(() => new Response('<html>Bad gateway</html>', { status: 503 }));
		const error = await createClient({ fetch })
			.request('GET', '/shedding/status')
			.catch((e: unknown) => e);

		expect(isUnavailable(error)).toBe(true);
		expect((error as ApiError).message).toMatch(/no agent attached/);
	});

	it('exposes Retry-After on 429', async () => {
		const { fetch } = fakeFetch(() => json(429, { error: 'too many attempts' }, { 'Retry-After': '8' }));
		const error = (await createClient({ fetch })
			.request('POST', '/auth/login', { skipUnauthorized: true })
			.catch((e: unknown) => e)) as ApiError;

		expect(error.status).toBe(429);
		expect(error.retryAfter).toBe(8);
	});

	it('calls onUnauthorized on 401 unless skipped', async () => {
		const { fetch } = fakeFetch(() => json(401, { error: 'unauthorized' }));
		const onUnauthorized = vi.fn();
		const client = createClient({ fetch, onUnauthorized });

		await expect(client.request('GET', '/projects')).rejects.toBeInstanceOf(ApiError);
		expect(onUnauthorized).toHaveBeenCalledTimes(1);

		await expect(client.request('GET', '/auth/session', { skipUnauthorized: true })).rejects.toBeInstanceOf(
			ApiError
		);
		expect(onUnauthorized).toHaveBeenCalledTimes(1);
	});

	it('maps network failures to status 0', async () => {
		const fetch = (async () => {
			throw new TypeError('Failed to fetch');
		}) as unknown as typeof globalThis.fetch;
		const error = (await createClient({ fetch })
			.request('GET', '/x')
			.catch((e: unknown) => e)) as ApiError;

		expect(error.status).toBe(0);
	});

	it('rethrows aborts untouched', async () => {
		const fetch = (async () => {
			throw new DOMException('aborted', 'AbortError');
		}) as unknown as typeof globalThis.fetch;
		const error = await createClient({ fetch })
			.request('GET', '/x')
			.catch((e: unknown) => e);

		expect(error).toBeInstanceOf(DOMException);
	});
});

describe('endpoints', () => {
	it('sends an explicit JSON body for a default rollback', async () => {
		const { makeApi } = await import('./endpoints.ts');
		const { fetch, calls } = fakeFetch(() => json(202, { deployment_id: 'd', status: 'queued', url: '/x' }));
		const api = makeApi(createClient({ fetch }));
		await api.deployments.rollback('shop', 'api');
		await api.deployments.rollback('shop', 'api', 'r1');
		expect(calls.map((c) => c.init.body)).toEqual(['{}', '{"release_id":"r1"}']);
		expect(calls[0].url).toBe('/api/v1/projects/shop/services/api/rollback');
	});

	it('sends deploy and rollback targets only when given', async () => {
		const { makeApi } = await import('./endpoints.ts');
		const { fetch, calls } = fakeFetch(() => json(202, { deployment_id: 'd', status: 'queued', url: '/x' }));
		const api = makeApi(createClient({ fetch }));
		await api.deployments.create('shop', 'api', 'img:1');
		await api.deployments.create('shop', 'api', 'img:2', { nodes: ['edge-1'] });
		await api.deployments.rollback('shop', 'api', undefined, { tags: ['prod'] });
		expect(calls.map((c) => c.init.body)).toEqual([
			'{"image":"img:1"}',
			'{"image":"img:2","targets":{"nodes":["edge-1"]}}',
			'{"targets":{"tags":["prod"]}}'
		]);
	});

	it('addresses nodes and their enrollment tokens', async () => {
		const { makeApi, streams } = await import('./endpoints.ts');
		const { fetch, calls } = fakeFetch(() => json(200, {}));
		const api = makeApi(createClient({ fetch }));
		await api.nodes.get('edge-1');
		await api.nodes.setTags('edge-1', ['prod']);
		await api.nodes.revoke('edge-1');
		await api.nodes.metrics('edge-1', { from: 1, to: 2, resolution: 'raw' });
		await api.nodes.createEnrollToken({ name: 'edge-2', ttl_secs: 900 });
		expect(calls.map((c) => [c.init.method, c.url, c.init.body ?? null])).toEqual([
			['GET', '/api/v1/nodes/edge-1', null],
			['PUT', '/api/v1/nodes/edge-1/tags', '{"tags":["prod"]}'],
			['DELETE', '/api/v1/nodes/edge-1', null],
			['GET', '/api/v1/nodes/edge-1/metrics?from=1&to=2&resolution=raw', null],
			['POST', '/api/v1/nodes/enroll-tokens', '{"name":"edge-2","ttl_secs":900}']
		]);
		expect(streams.logs('/api/v1', 'shop', 'api', { follow: true, node: 'edge-1' })).toBe(
			'/api/v1/projects/shop/services/api/logs?follow=true&node=edge-1'
		);
	});
});

describe('client-side error messages', () => {
	afterEach(() => {
		i18n.locale = 'en';
	});

	it('are in the current language; server messages are kept as sent', async () => {
		expect((await errorFromResponse(new Response('', { status: 403 }))).message).toBe('Forbidden.');
		i18n.locale = 'es';
		expect((await errorFromResponse(new Response('', { status: 403 }))).message).toBe('Acceso denegado.');
		expect((await errorFromResponse(new Response('', { status: 502 }))).message).toBe('La solicitud falló (HTTP 502).');
		const fromServer = new Response(JSON.stringify({ error: 'project not found' }), { status: 404 });
		expect((await errorFromResponse(fromServer)).message).toBe('project not found');
	});
});
