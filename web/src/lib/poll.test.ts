import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { poll } from './poll.ts';

describe('poll', () => {
	beforeEach(() => vi.useFakeTimers());
	afterEach(() => vi.useRealTimers());

	it('repeats until the task returns false', async () => {
		let n = 0;
		poll(async () => ++n < 3, 100);
		await vi.advanceTimersByTimeAsync(1000);
		expect(n).toBe(3);
	});

	it('keeps going after failures and stops on demand', async () => {
		let n = 0;
		const stop = poll(async () => {
			n++;
			throw new Error('offline');
		}, 100);
		await vi.advanceTimersByTimeAsync(250);
		stop();
		await vi.advanceTimersByTimeAsync(1000);
		expect(n).toBe(2);
	});
});
