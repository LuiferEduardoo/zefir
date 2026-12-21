// Busy/error state of a user action (a button press, a form submit).

import { errorMessage } from '../api/client.ts';

export class Action {
	busy = $state(false);
	error = $state<string | null>(null);

	/** Runs `fn`, recording busy and error state; resolves to undefined on failure. */
	async run<T>(fn: () => Promise<T>): Promise<T | undefined> {
		this.busy = true;
		this.error = null;
		try {
			return await fn();
		} catch (e) {
			this.error = errorMessage(e);
			return undefined;
		} finally {
			this.busy = false;
		}
	}

	reset(): void {
		this.error = null;
	}
}
