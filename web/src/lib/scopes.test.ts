import { describe, expect, it } from 'vitest';
import type { Scope } from './api/types.ts';
import { allows, SCOPES } from './scopes.ts';

describe('allows', () => {
	it('includes the scopes below the held one, and no other', () => {
		const allowed = (held: Scope[]) => SCOPES.filter((scope) => allows(held, scope));
		expect(allowed([])).toEqual([]);
		expect(allowed(['read'])).toEqual(['read']);
		expect(allowed(['deploy'])).toEqual(['read', 'deploy']);
		expect(allowed(['admin'])).toEqual(['read', 'deploy', 'admin']);
		expect(allowed(['read', 'admin'])).toEqual(['read', 'deploy', 'admin']);
	});

	it('refuses a scope it does not know', () => {
		expect(allows(['owner' as Scope], 'read')).toBe(false);
	});
});
