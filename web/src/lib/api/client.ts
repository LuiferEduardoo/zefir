// Minimal typed HTTP client for the Zefir API.
//
// - Session cookie auth (`credentials: 'same-origin'`).
// - `X-CSRF-Token` on every mutating request.
// - Errors become `ApiError { status, message, retryAfter }`.
// - A 401 calls `onUnauthorized` (the app clears the session and goes to /login).

import { t } from '../i18n/i18n.svelte.ts';

export const API_BASE = '/api/v1';

const MUTATING = new Set(['POST', 'PUT', 'PATCH', 'DELETE']);

export type Method = 'GET' | 'POST' | 'PUT' | 'PATCH' | 'DELETE';

export type QueryValue = string | number | boolean | null | undefined;

export class ApiError extends Error {
	readonly status: number;
	/** Seconds to wait before retrying (from `Retry-After`), when given. */
	readonly retryAfter: number | null;

	constructor(status: number, message: string, retryAfter: number | null = null) {
		super(message);
		this.name = 'ApiError';
		this.status = status;
		this.retryAfter = retryAfter;
	}

	/** No agent attached, or monitoring disabled. */
	get unavailable(): boolean {
		return this.status === 503;
	}
}

export interface RequestOptions {
	body?: unknown;
	query?: Record<string, QueryValue>;
	signal?: AbortSignal;
	/** Do not call `onUnauthorized` on 401 (login, setup, session probes). */
	skipUnauthorized?: boolean;
}

export interface ClientOptions {
	baseUrl?: string;
	fetch?: typeof fetch;
	getCsrfToken?: () => string | null | undefined;
	onUnauthorized?: () => void;
}

export interface ApiClient {
	request<T>(method: Method, path: string, options?: RequestOptions): Promise<T>;
}

/** Builds `path?query`, skipping `null`/`undefined`/empty values. */
export function buildUrl(base: string, path: string, query?: Record<string, QueryValue>): string {
	let url = base + path;
	if (query) {
		const params = new URLSearchParams();
		for (const [key, value] of Object.entries(query)) {
			if (value === null || value === undefined || value === '') continue;
			params.append(key, String(value));
		}
		const qs = params.toString();
		if (qs) url += (url.includes('?') ? '&' : '?') + qs;
	}
	return url;
}

/**
 * Parses a `Retry-After` header: delta seconds or an HTTP date.
 * Returns whole seconds (>= 0) or null.
 */
export function parseRetryAfter(value: string | null, now: number = Date.now()): number | null {
	if (value === null) return null;
	const trimmed = value.trim();
	if (trimmed === '') return null;
	if (/^\d+$/.test(trimmed)) return Number(trimmed);
	const date = Date.parse(trimmed);
	if (Number.isNaN(date)) return null;
	return Math.max(0, Math.ceil((date - now) / 1000));
}

function defaultMessage(status: number): string {
	switch (status) {
		case 0:
			return t('shell.apiNetworkError');
		case 401:
			return t('shell.apiNotAuthenticated');
		case 403:
			return t('shell.apiForbidden');
		case 404:
			return t('shell.apiNotFound');
		case 409:
			return t('shell.apiConflict');
		case 429:
			return t('shell.apiTooManyAttempts');
		case 503:
			return t('shell.apiUnavailable');
		default:
			return t('shell.apiRequestFailed', { status });
	}
}

/** Builds an `ApiError` from a failed response (its `{"error"}` body, `Retry-After`). */
export async function errorFromResponse(response: Response): Promise<ApiError> {
	let message = '';
	try {
		const text = await response.text();
		if (text) {
			try {
				const parsed: unknown = JSON.parse(text);
				if (parsed && typeof parsed === 'object' && 'error' in parsed) {
					const err = (parsed as { error: unknown }).error;
					if (typeof err === 'string') message = err;
				}
			} catch {
				// Not JSON (a proxy error page, for example): ignore the body.
			}
		}
	} catch {
		// Body unreadable: fall back to the default message.
	}
	return new ApiError(
		response.status,
		message || defaultMessage(response.status),
		parseRetryAfter(response.headers.get('Retry-After'))
	);
}

export function createClient(options: ClientOptions = {}): ApiClient {
	const base = options.baseUrl ?? API_BASE;

	async function request<T>(method: Method, path: string, opts: RequestOptions = {}): Promise<T> {
		const doFetch = options.fetch ?? globalThis.fetch.bind(globalThis);
		const headers: Record<string, string> = { Accept: 'application/json' };
		const init: RequestInit = { method, headers, credentials: 'same-origin', signal: opts.signal };

		if (opts.body !== undefined) {
			headers['Content-Type'] = 'application/json';
			init.body = JSON.stringify(opts.body);
		}
		if (MUTATING.has(method)) {
			const csrf = options.getCsrfToken?.();
			if (csrf) headers['X-CSRF-Token'] = csrf;
		}

		let response: Response;
		try {
			response = await doFetch(buildUrl(base, path, opts.query), init);
		} catch (cause) {
			if (cause instanceof DOMException && cause.name === 'AbortError') throw cause;
			throw new ApiError(0, defaultMessage(0));
		}

		if (!response.ok) {
			const error = await errorFromResponse(response);
			if (response.status === 401 && !opts.skipUnauthorized) options.onUnauthorized?.();
			throw error;
		}

		if (response.status === 204 || response.status === 205) return undefined as T;
		const text = await response.text();
		if (!text) return undefined as T;
		try {
			return JSON.parse(text) as T;
		} catch {
			throw new ApiError(response.status, t('shell.apiInvalidJson'));
		}
	}

	return { request };
}

/** Encodes one path segment (project, service, secret key, id…). */
export const seg = (value: string): string => encodeURIComponent(value);

/** Human-readable message for any thrown value. */
export function errorMessage(error: unknown): string {
	if (error instanceof ApiError) return error.message;
	if (error instanceof Error) return error.message;
	return String(error);
}

export function isUnavailable(error: unknown): boolean {
	return error instanceof ApiError && error.status === 503;
}
