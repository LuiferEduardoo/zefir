import { describe, expect, it } from 'vitest';
import { ApiError } from '../api/client.ts';
import { Action } from './action.svelte.ts';

describe('Action', () => {
	it('returns the result and clears the error', async () => {
		const action = new Action();
		action.error = 'old';
		await expect(action.run(async () => 42)).resolves.toBe(42);
		expect(action.error).toBeNull();
		expect(action.busy).toBe(false);
	});

	it('records the error message', async () => {
		const action = new Action();
		const result = await action.run(async () => {
			throw new ApiError(409, 'a deployment is already running');
		});
		expect(result).toBeUndefined();
		expect(action.error).toBe('a deployment is already running');
	});
});
