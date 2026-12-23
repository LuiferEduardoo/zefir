import { render } from 'svelte/server';
import { afterEach, describe, expect, it } from 'vitest';
import type { NodeInfo } from '../../api/types.ts';
import { i18n } from '../../i18n/i18n.svelte.ts';
import { DAY } from '../../nodes.ts';
import NodeSummary from './NodeSummary.svelte';

const node: NodeInfo = {
	id: 'n1',
	name: 'edge-1',
	tags: [],
	status: 'offline',
	local: false,
	agent_version: '0.3.1',
	last_seen_at: 5,
	cert_fingerprint: '9c0e',
	cert_not_after: DAY,
	created_at: 0,
	connected: false,
	heartbeat: { status: 'lost', last_seen: 9 }
};

afterEach(() => {
	i18n.locale = 'en';
});

describe('NodeSummary', () => {
	it('speaks Spanish', () => {
		i18n.locale = 'es';
		const { body } = render(NodeSummary, { props: { node, now: 2 * DAY } });
		expect(body).toContain('>Versión del agente<');
		expect(body).toContain('sin conexión');
		expect(body).toContain('caducado');
		expect(body).toContain('perdido');
		expect(body).toContain('>no<');
	});

	it('shows the session, version and certificate', () => {
		const { body } = render(NodeSummary, { props: { node, now: 2 * DAY } });
		expect(body).toContain('offline');
		expect(body).toContain('0.3.1');
		expect(body).toContain('expired');
		expect(body).toContain('9c0e');
		expect(body).toContain('lost');
	});

	it('needs no certificate for the local node', () => {
		const local = { ...node, local: true, cert_not_after: null, cert_fingerprint: null };
		const { body } = render(NodeSummary, { props: { node: local, now: 0 } });
		expect(body).toContain('not needed (local node)');
		expect(body).not.toContain('fingerprint');
	});
});
