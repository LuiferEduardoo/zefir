// Recent live events in words, kept while the app shell is mounted.

import { describeEvent, type ActivityItem } from '../live-format.ts';
import { live } from './live.svelte.ts';

const MAX_ITEMS = 50;

class Activity {
	items = $state<ActivityItem[]>([]);
	#stop: (() => void) | null = null;

	start(): void {
		if (this.#stop) return;
		this.#stop = live.subscribe((event) => {
			const item = describeEvent(event);
			if (item) this.items = [item, ...this.items].slice(0, MAX_ITEMS);
		});
	}

	stop(): void {
		this.#stop?.();
		this.#stop = null;
		this.items = [];
	}
}

export const activity = new Activity();
