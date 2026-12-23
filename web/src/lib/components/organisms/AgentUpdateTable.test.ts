import { render } from 'svelte/server';
import { afterEach, describe, expect, it } from 'vitest';
import { i18n } from '../../i18n/i18n.svelte.ts';
import AgentUpdateTable from './AgentUpdateTable.svelte';

afterEach(() => {
	i18n.locale = 'en';
});

const agents = [
	{ node: 'edge-1', version: '0.3.0', state: 'updated' as const, error: null },
	{ node: 'edge-2', version: '0.2.0', state: 'failed' as const, error: 'did not come back with 0.3.0' },
	{ node: 'edge-3', version: null, state: 'offline' as const, error: null }
];

describe('AgentUpdateTable', () => {
	it('lists every node with its version, state and error', () => {
		const { body } = render(AgentUpdateTable, { props: { agents } });
		for (const text of ['edge-1', 'Updated', 'edge-2', 'Failed', 'did not come back', 'edge-3', 'Offline', '—']) {
			expect(body).toContain(text);
		}
	});

	it('says when there is no other node, in Spanish too', () => {
		expect(render(AgentUpdateTable, { props: { agents: [] } }).body).toContain('No other node');
		i18n.locale = 'es';
		const { body } = render(AgentUpdateTable, { props: { agents } });
		expect(body).toContain('Actualizado');
		expect(body).toContain('Desconectado');
	});
});
