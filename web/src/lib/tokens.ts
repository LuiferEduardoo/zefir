// API token helpers.

import { t } from './i18n/i18n.svelte.ts';
import type { Scope } from './api/types.ts';

/** What a scope allows, in the current language. */
export function scopeHelp(scope: Scope): string {
	return t(`shell.scopeHelp.${scope}`);
}

/** Validates the token form; scopes include the ones below them, so one is enough. */
export function tokenBody(
	name: string,
	scope: Scope,
	ttlDays: string
): { body: { name: string; scopes: Scope[]; ttl_days?: number } | null; errors: Record<string, string> } {
	const errors: Record<string, string> = {};
	const trimmed = name.trim();
	if (!trimmed) errors.name = t('shell.nameRequired');
	const body: { name: string; scopes: Scope[]; ttl_days?: number } = { name: trimmed, scopes: [scope] };
	const ttl = ttlDays.trim();
	if (ttl) {
		const n = /^\d+$/.test(ttl) ? Number(ttl) : NaN;
		if (!(n >= 1 && n <= 3650)) errors.ttl = t('shell.tokenTtlInvalid');
		else body.ttl_days = n;
	}
	return { body: Object.keys(errors).length ? null : body, errors };
}
