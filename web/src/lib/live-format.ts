// Human-readable descriptions of live events for the activity feed.

import type { LiveEvent, ServiceRef } from './api/types.ts';
import { formatDuration, formatPercent } from './format.ts';

export interface ActivityItem {
	at: number;
	tone: 'neutral' | 'success' | 'warning' | 'danger' | 'info';
	text: string;
}

const name = (s: ServiceRef) => `${s.project}/${s.name}`;

/** Describes an event; `null` for events not shown in the feed (metrics samples). */
export function describeEvent(event: LiveEvent, now: number = Date.now()): ActivityItem | null {
	switch (event.type) {
		case 'metrics':
			return null;
		case 'health_changed': {
			const d = event.data;
			const tone = d.to === 'healthy' ? 'success' : d.to === 'unhealthy' ? 'danger' : 'neutral';
			const reason = d.reason ? `: ${d.reason}` : '';
			return { at: d.at, tone, text: `${name(d.service)} is ${d.to} (was ${d.from})${reason}` };
		}
		case 'crash_loop':
			return {
				at: event.data.at,
				tone: 'danger',
				text: `${name(event.data.service)} is crash looping (${event.data.crashes} crashes in ${formatDuration(event.data.window_secs)})`
			};
		case 'crash_loop_recovered':
			return { at: event.data.at, tone: 'success', text: `${name(event.data.service)} stopped crash looping` };
		case 'disk_usage': {
			const d = event.data;
			return {
				at: d.at,
				tone: d.raised ? 'warning' : 'success',
				text: d.raised
					? `Disk ${d.mount} at ${formatPercent(d.used_percent)} (threshold ${formatPercent(d.threshold, 0)})`
					: `Disk ${d.mount} back under ${formatPercent(d.threshold, 0)} (${formatPercent(d.used_percent)})`
			};
		}
		case 'auto_restarted': {
			const d = event.data;
			const error = d.error ? ` (failed: ${d.error})` : '';
			return {
				at: d.at,
				tone: d.error ? 'danger' : 'warning',
				text: `${name(d.service)} was restarted automatically, attempt ${d.attempt}${error}`
			};
		}
		case 'shedding': {
			const d = event.data;
			const list = d.services.map(name).join(', ') || 'no services';
			return d.active
				? { at: d.at, tone: 'warning', text: `Shedding stopped ${list} to protect node ${d.node}` }
				: { at: d.at, tone: 'success', text: `Shedding ended on ${d.node}; restored ${list}` };
		}
		case 'alert': {
			const d = event.data;
			const firing = d.status === 'firing';
			return {
				at: firing ? d.created_at : (d.resolved_at ?? d.created_at),
				tone: firing ? (d.severity === 'critical' ? 'danger' : d.severity === 'warning' ? 'warning' : 'info') : 'success',
				text: `${firing ? 'Alert' : 'Resolved'}: ${d.title}`
			};
		}
		case 'node_liveness':
			return {
				at: event.data.at,
				tone: event.data.status === 'online' ? 'success' : 'danger',
				text: `Node ${event.data.node} is ${event.data.status}`
			};
		case 'lagged':
			return {
				at: now,
				tone: 'warning',
				text: `Missed ${event.data.skipped} live event${event.data.skipped === 1 ? '' : 's'} (the connection fell behind)`
			};
	}
}
