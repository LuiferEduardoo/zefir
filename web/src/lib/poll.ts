// Repeats an async task while a page is mounted.

/**
 * Calls `task` every `ms` until it returns `false` or the returned stop
 * function is called. A failing task is retried at the next tick.
 */
export function poll(task: () => Promise<boolean | void>, ms: number): () => void {
	let stopped = false;
	let timer: ReturnType<typeof setTimeout> | null = null;
	const tick = async () => {
		if (stopped) return;
		let again = true;
		try {
			again = (await task()) !== false;
		} catch {
			again = true;
		}
		if (again && !stopped) timer = setTimeout(tick, ms);
	};
	timer = setTimeout(tick, ms);
	return () => {
		stopped = true;
		if (timer) clearTimeout(timer);
	};
}
