import { describe, expect, it } from 'vitest';
import { isActive } from './nav.ts';

describe('isActive', () => {
	it('matches sections by prefix and the root exactly', () => {
		expect(isActive('/', '/')).toBe(true);
		expect(isActive('/', '/alerts')).toBe(false);
		expect(isActive('/alerts', '/alerts')).toBe(true);
		expect(isActive('/projects', '/projects/shop/services/api')).toBe(true);
		expect(isActive('/projects', '/projectsx')).toBe(false);
	});
});
