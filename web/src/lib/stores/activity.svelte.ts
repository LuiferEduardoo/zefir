// Recent live events in words, kept while the app shell is mounted.
//
// The events themselves are kept (not their sentences), so the feed is
// described again in the new language when the dashboard's language changes.

import type { LiveEvent } from '../api/types.ts';
import { describeEvent, type ActivityItem } from '../live-format.ts';
import { live } from './live.svelte.ts';

const MAX_ITEMS = 50;

interface Entry {
	event: LiveEvent;
	/** When the event was received (the time of events without their own). */
	receivedAt: number;
}

class Activity {
	#entries = $state.raw<Entry[]>([]);
	#stop: (() => void) | null = null;

	/** The feed, newest first, in the current language. */
	get items(): ActivityItem[] {
		const items: ActivityItem[] = [];
		for (const { event, receivedAt } of this.#entries) {
			const item = describeEvent(event, receivedAt);
			if (item) items.push(item);
		}
		return items;
	}

	start(): void {
		if (this.#stop) return;
		this.#stop = live.subscribe((event) => {
			if (!describeEvent(event)) return;
			this.#entries = [{ event, receivedAt: Date.now() }, ...this.#entries].slice(0, MAX_ITEMS);
		});
	}

	stop(): void {
		this.#stop?.();
		this.#stop = null;
		this.#entries = [];
	}
}

export const activity = new Activity();
