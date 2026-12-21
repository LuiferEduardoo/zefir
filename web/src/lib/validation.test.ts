import { describe, expect, it } from 'vitest';
import { validatePassword, validateUsername } from './validation.ts';

describe('validation', () => {
	it('checks usernames', () => {
		expect(validateUsername('admin.ops-1_x')).toBeNull();
		expect(validateUsername('')).not.toBeNull();
		expect(validateUsername('bad name')).not.toBeNull();
		expect(validateUsername('a'.repeat(65))).not.toBeNull();
	});

	it('checks password length', () => {
		expect(validatePassword('x'.repeat(12))).toBeNull();
		expect(validatePassword('x'.repeat(11))).not.toBeNull();
		expect(validatePassword('x'.repeat(1025))).not.toBeNull();
	});
});
