// Human-readable descriptions of live events for the activity feed.

import type { LiveEvent, ServiceRef } from './api/types.ts';
import { formatDuration, formatPercent } from './format.ts';
import { t, tn, tv } from './i18n/i18n.svelte.ts';

export interface ActivityItem {
	at: number;
	tone: 'neutral' | 'success' | 'warning' | 'danger' | 'info';
	text: string;
}

const name = (s: ServiceRef) => `${s.project}/${s.name}`;

/**
 * Describes an event in the current language; `null` for events not shown in
 * the feed (metrics samples).
 */
export function describeEvent(event: LiveEvent, now: number = Date.now()): ActivityItem | null {
	switch (event.type) {
		case 'metrics':
			return null;
		case 'health_changed': {
			const d = event.data;
			const tone = d.to === 'healthy' ? 'success' : d.to === 'unhealthy' ? 'danger' : 'neutral';
			const params = { service: name(d.service), to: tv('state', d.to), from: tv('state', d.from) };
			const text = d.reason
				? t('ops.event.healthChangedReason', { ...params, reason: d.reason })
				: t('ops.event.healthChanged', params);
			return { at: d.at, tone, text };
		}
		case 'crash_loop':
			return {
				at: event.data.at,
				tone: 'danger',
				text: t('ops.event.crashLoop', {
					service: name(event.data.service),
					crashes: event.data.crashes,
					window: formatDuration(event.data.window_secs)
				})
			};
		case 'crash_loop_recovered':
			return { at: event.data.at, tone: 'success', text: t('ops.event.crashLoopRecovered', { service: name(event.data.service) }) };
		case 'disk_usage': {
			const d = event.data;
			const params = { mount: d.mount, used: formatPercent(d.used_percent), threshold: formatPercent(d.threshold, 0) };
			return {
				at: d.at,
				tone: d.raised ? 'warning' : 'success',
				text: d.raised ? t('ops.event.diskRaised', params) : t('ops.event.diskCleared', params)
			};
		}
		case 'auto_restarted': {
			const d = event.data;
			const params = { service: name(d.service), attempt: d.attempt };
			return {
				at: d.at,
				tone: d.error ? 'danger' : 'warning',
				text: d.error
					? t('ops.event.autoRestartFailed', { ...params, error: d.error })
					: t('ops.event.autoRestarted', params)
			};
		}
		case 'shedding': {
			const d = event.data;
			const services = d.services.map(name).join(', ') || t('ops.event.noServices');
			return d.active
				? { at: d.at, tone: 'warning', text: t('ops.event.sheddingStarted', { services, node: d.node }) }
				: { at: d.at, tone: 'success', text: t('ops.event.sheddingEnded', { services, node: d.node }) };
		}
		case 'alert': {
			const d = event.data;
			const firing = d.status === 'firing';
			return {
				at: firing ? d.created_at : (d.resolved_at ?? d.created_at),
				tone: firing ? (d.severity === 'critical' ? 'danger' : d.severity === 'warning' ? 'warning' : 'info') : 'success',
				text: t(firing ? 'ops.event.alertFiring' : 'ops.event.alertResolved', { title: d.title })
			};
		}
		case 'backup': {
			const d = event.data;
			// Only the end of a job: its steps are on the Backups page.
			if (d.status !== 'succeeded' && d.status !== 'failed') return null;
			const what = d.kind === 'restore' ? 'restore' : 'backup';
			const service = `${d.project}/${d.service}`;
			return {
				at: d.finished_at ?? now,
				tone: d.status === 'succeeded' ? 'success' : 'danger',
				text:
					d.status === 'succeeded'
						? t(`backups.event.${what}Succeeded`, { service })
						: t(`backups.event.${what}Failed`, { service, error: d.error ?? '?' })
			};
		}
		case 'node_liveness':
			return {
				at: event.data.at,
				tone: event.data.status === 'online' ? 'success' : 'danger',
				text: t('ops.event.nodeLiveness', { node: event.data.node, status: tv('state', event.data.status) })
			};
		case 'lagged':
			return {
				at: now,
				tone: 'warning',
				text: tn('ops.event.lagged', event.data.skipped)
			};
	}
}
