import { describe, expect, it } from 'vitest';
import { tokenBody } from './tokens.ts';

describe('tokenBody', () => {
	it('builds a body with an optional expiry', () => {
		expect(tokenBody(' ci ', 'deploy', '')).toEqual({ body: { name: 'ci', scopes: ['deploy'] }, errors: {} });
		expect(tokenBody('ci', 'read', '90').body).toEqual({ name: 'ci', scopes: ['read'], ttl_days: 90 });
	});

	it('validates name and ttl', () => {
		expect(Object.keys(tokenBody('', 'admin', '0').errors).sort()).toEqual(['name', 'ttl']);
		expect(tokenBody('x', 'admin', '3651').body).toBeNull();
		expect(tokenBody('x', 'admin', '1.5').body).toBeNull();
	});
});
