import { afterEach, describe, expect, it } from 'vitest';
import type { Alert, Backup } from './api/types.ts';
import { i18n } from './i18n/i18n.svelte.ts';
import { describeEvent } from './live-format.ts';

const service = { id: 's', project: 'shop', name: 'api' };

afterEach(() => {
	i18n.locale = 'en';
});

describe('describeEvent', () => {
	it('skips metrics samples', () => {
		expect(describeEvent({ type: 'metrics', data: { node: 'local', at: 1, host: null, services: [] } })).toBeNull();
	});

	it('describes events in Spanish', () => {
		i18n.locale = 'es';
		expect(
			describeEvent({
				type: 'health_changed',
				data: { node: 'local', at: 5, service, from: 'healthy', to: 'unhealthy', reason: 'HTTP 500' }
			})?.text
		).toBe('shop/api pasó a no saludable (antes: saludable): HTTP 500');
		expect(describeEvent({ type: 'lagged', data: { skipped: 3 } }, 1)?.text).toBe(
			'Se perdieron 3 eventos en vivo (la conexión se quedó atrás)'
		);
	});

	it('describes health changes with their tone', () => {
		expect(
			describeEvent({
				type: 'health_changed',
				data: { node: 'local', at: 5, service, from: 'healthy', to: 'unhealthy', reason: 'HTTP 500' }
			})
		).toEqual({ at: 5, tone: 'danger', text: 'shop/api is unhealthy (was healthy): HTTP 500' });
	});

	it('describes shedding cycles', () => {
		const item = describeEvent({ type: 'shedding', data: { node: 'local', at: 1, active: true, services: [service] } });
		expect(item?.tone).toBe('warning');
		expect(item?.text).toContain('shop/api');
	});

	it('describes alerts by status and severity', () => {
		const alert: Alert = {
			id: 'a',
			kind: 'service_down',
			severity: 'critical',
			status: 'firing',
			fingerprint: 'f',
			node: 'local',
			service,
			title: 'Service shop/api is down',
			message: '',
			created_at: 10,
			resolved_at: null,
			notified_at: null,
			suppressed: null
		};
		expect(describeEvent({ type: 'alert', data: alert })?.tone).toBe('danger');
		const resolved = describeEvent({ type: 'alert', data: { ...alert, status: 'resolved', resolved_at: 20 } });
		expect(resolved).toEqual({ at: 20, tone: 'success', text: 'Resolved: Service shop/api is down' });
	});

	it('describes only the end of a backup or restore', () => {
		const data = { kind: 'restore', project: 'shop', service: 'db', status: 'failed', error: 'no space left', finished_at: 7 } as Backup;
		expect(describeEvent({ type: 'backup', data })).toEqual({
			at: 7,
			tone: 'danger',
			text: 'Restore of shop/db failed: no space left'
		});
		expect(describeEvent({ type: 'backup', data: { ...data, status: 'running' } })).toBeNull();
	});

	it('describes lagging at the current time', () => {
		expect(describeEvent({ type: 'lagged', data: { skipped: 1 } }, 99)).toEqual({
			at: 99,
			tone: 'warning',
			text: 'Missed 1 live event (the connection fell behind)'
		});
	});
});
