// Scopes: what an API token may do, and the role of a user (docs/api.md).

import type { Scope } from './api/types.ts';

/** Every scope, each including the ones before it. */
export const SCOPES: readonly Scope[] = ['read', 'deploy', 'admin'];

/** Whether one of the `held` scopes includes `required`. */
export function allows(held: readonly Scope[], required: Scope): boolean {
	return held.some((scope) => SCOPES.indexOf(scope) >= SCOPES.indexOf(required));
}
