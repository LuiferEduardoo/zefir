// The panels that a role may read but not change show no action.

import { render } from 'svelte/server';
import { describe, expect, it } from 'vitest';
import type { AlertChannel, MaskedSecret, Release } from '../../api/types.ts';
import { policyToDraft } from '../../shedding-form.ts';
import ChannelList from './ChannelList.svelte';
import ReleaseList from './ReleaseList.svelte';
import SecretsPanel from './SecretsPanel.svelte';
import SheddingPolicyForm from './SheddingPolicyForm.svelte';

describe('panels without permission to act', () => {
	it('ReleaseList offers no rollback', () => {
		const release = (id: string) => ({ id, image: `app:${id}`, created_at: 0 }) as Release;
		const releases = [release('r2'), release('r1')];
		const readOnly = render(ReleaseList, { props: { releases, busy: false } }).body;
		expect(readOnly).toContain('app:r1');
		expect(readOnly).not.toContain('<button');
		const props = { releases, busy: false, onRollback: () => {} };
		expect(render(ReleaseList, { props }).body).toContain('<button');
	});

	it('SecretsPanel lists the names without a form', () => {
		const secrets = [{ key: 'API_KEY', value: '••••', scope: 'project', updated_at: 0 }] as MaskedSecret[];
		const base = { secrets, scope: 'project' as const, busy: false, error: null };
		const readOnly = render(SecretsPanel, { props: base }).body;
		expect(readOnly).toContain('API_KEY');
		expect(readOnly).not.toMatch(/<(button|input|form)/);
		const props = { ...base, onSet: async () => true, onDelete: () => {} };
		expect(render(SecretsPanel, { props }).body).toContain('<form');
	});

	it('ChannelList shows the minimum severity as text', () => {
		const channel = {
			id: 'c1',
			name: 'ops',
			kind: 'slack',
			target: 'hooks.slack.com',
			enabled: true,
			min_severity: 'warning'
		} as AlertChannel;
		const base = {
			channels: [channel],
			busyId: null,
			onToggle: () => {},
			onSeverity: () => {},
			onReplaceConfig: async () => true,
			onTest: () => {},
			onDelete: () => {}
		};
		const readOnly = render(ChannelList, { props: { ...base, readonly: true } }).body;
		expect(readOnly).toContain('ops');
		expect(readOnly).toContain('warning');
		expect(readOnly).not.toMatch(/<(button|select)/);
		expect(render(ChannelList, { props: base }).body).toContain('<select');
	});

	it('SheddingPolicyForm shows the values, disabled and without buttons', () => {
		const levels = { memory_percent: 90, cpu_percent: 0, sustain_secs: 30 };
		const draft = policyToDraft({
			enabled: true,
			expendable: levels,
			normal: levels,
			recovery: levels,
			cooldown_secs: 60,
			stagger_secs: 10
		});
		const base = { draft, errors: {}, source: 'api' as const, busy: false, error: null, onSave: () => {}, onReset: () => {} };
		const readOnly = render(SheddingPolicyForm, { props: { ...base, readonly: true } }).body;
		expect(readOnly).not.toContain('<button');
		expect(readOnly.match(/<input[^>]*>/g)?.every((input) => input.includes('disabled'))).toBe(true);
		expect(render(SheddingPolicyForm, { props: base }).body).toContain('<button');
	});
});
