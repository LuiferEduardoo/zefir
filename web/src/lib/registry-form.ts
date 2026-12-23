// Private container registry credentials: form validation and the request it
// builds. The Control Plane normalizes the host itself; the preview here mirrors
// its rules so the form can say which registry a credential applies to.

import { t } from './i18n/i18n.svelte.ts';
import type { RegistryCredential, RegistryCredentialBody } from './api/types.ts';

export interface RegistryFields {
	host: string;
	username: string;
	password: string;
}

export interface RegistryRequest {
	host: string;
	body: RegistryCredentialBody;
}

export const emptyRegistryFields = (): RegistryFields => ({ host: '', username: '', password: '' });

/** Aliases of Docker Hub that the server stores as `docker.io`. */
const DOCKER_HUB_ALIASES = new Set(['index.docker.io', 'registry-1.docker.io', 'registry.hub.docker.com']);

/** A DNS name, an IPv4 address or a bracketed IPv6 address, with an optional port. */
const HOST_PATTERN =
	/^([a-z0-9]([a-z0-9-]*[a-z0-9])?(\.[a-z0-9]([a-z0-9-]*[a-z0-9])?)*|\[[0-9a-f:.]+\])(:\d{1,5})?$/;

/**
 * The host the server will store for `input`: lowercase, without an
 * `http(s)://` scheme or a trailing path, Docker Hub aliases mapped to `docker.io`.
 */
export function normalizeRegistryHost(input: string): string {
	let host = input.trim().toLowerCase();
	host = host.replace(/^https?:\/\//, '');
	const slash = host.indexOf('/');
	if (slash !== -1) host = host.slice(0, slash);
	return DOCKER_HUB_ALIASES.has(host) ? 'docker.io' : host;
}

/** Validates the form and builds the `PUT /registries/{host}` request. */
export function registryRequest(fields: RegistryFields): {
	request: RegistryRequest | null;
	errors: Record<string, string>;
} {
	const errors: Record<string, string> = {};
	const host = normalizeRegistryHost(fields.host);
	if (!host) errors.host = t('shell.registryHostRequired');
	else if (!HOST_PATTERN.test(host)) errors.host = t('shell.registryHostInvalid');
	const username = fields.username.trim();
	if (!username) errors.username = t('shell.usernameRequired');
	// The password is sent as typed: tokens are opaque.
	if (!fields.password) errors.password = t('shell.registryPasswordRequired');
	return {
		request: Object.keys(errors).length ? null : { host, body: { username, password: fields.password } },
		errors
	};
}

/**
 * Submits the form: validates it, hands the request to `onSubmit` and returns
 * the fields to show next. The password never outlives a submission that
 * reached `onSubmit`, saved or not; host and username are cleared once saved.
 */
export async function submitRegistryForm(
	fields: RegistryFields,
	onSubmit: (request: RegistryRequest) => Promise<boolean>
): Promise<{ fields: RegistryFields; errors: Record<string, string> }> {
	const { request, errors } = registryRequest(fields);
	if (!request) return { fields, errors };
	const saved = await onSubmit(request);
	return { fields: saved ? emptyRegistryFields() : { ...fields, password: '' }, errors };
}

/** `credentials` with `saved` added or replaced, sorted by host like the API. */
export function upsertCredential(
	credentials: readonly RegistryCredential[],
	saved: RegistryCredential
): RegistryCredential[] {
	return [...credentials.filter((c) => c.host !== saved.host), saved].sort((a, b) =>
		a.host < b.host ? -1 : a.host > b.host ? 1 : 0
	);
}
