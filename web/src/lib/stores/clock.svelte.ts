// A coarse shared clock so relative times ("5 minutes ago") stay current.

class Clock {
	now = $state(Date.now());
	#started = false;

	/** Starts ticking (idempotent); called by the app shell. */
	start(intervalMs = 15_000): void {
		if (this.#started) return;
		this.#started = true;
		setInterval(() => (this.now = Date.now()), intervalMs);
	}
}

export const clock = new Clock();
