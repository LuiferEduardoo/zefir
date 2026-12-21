// API token helpers.

import type { Scope } from './api/types.ts';

export const SCOPE_HELP: Record<Scope, string> = {
	read: 'Read everything except the admin listings, including live events and logs.',
	deploy: 'Read, plus deploy, roll back, start, stop and restart services.',
	admin: 'Everything: catalog, secrets, shedding, alert channels, users, tokens and the audit log.'
};

/** Validates the token form; scopes include the ones below them, so one is enough. */
export function tokenBody(
	name: string,
	scope: Scope,
	ttlDays: string
): { body: { name: string; scopes: Scope[]; ttl_days?: number } | null; errors: Record<string, string> } {
	const errors: Record<string, string> = {};
	const trimmed = name.trim();
	if (!trimmed) errors.name = 'The name is required.';
	const body: { name: string; scopes: Scope[]; ttl_days?: number } = { name: trimmed, scopes: [scope] };
	const ttl = ttlDays.trim();
	if (ttl) {
		const n = /^\d+$/.test(ttl) ? Number(ttl) : NaN;
		if (!(n >= 1 && n <= 3650)) errors.ttl = 'Use 1-3650 days, or leave empty for no expiry.';
		else body.ttl_days = n;
	}
	return { body: Object.keys(errors).length ? null : body, errors };
}
