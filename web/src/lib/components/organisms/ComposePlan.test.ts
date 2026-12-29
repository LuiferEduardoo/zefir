import { render } from 'svelte/server';
import { afterEach, describe, expect, it } from 'vitest';
import type { ComposePreview } from '../../api/types.ts';
import { emptyComposeFields, emptyServiceFields } from '../../compose.ts';
import { i18n } from '../../i18n/i18n.svelte.ts';
import ComposeForm from './ComposeForm.svelte';
import ComposePlan from './ComposePlan.svelte';

const preview: ComposePreview = {
	project: 'shop',
	suggested_name: 'store',
	blocked: false,
	digest: 'abc',
	conflicts: [],
	findings: [
		{
			level: 'warning',
			code: 'ports-not-published',
			service: 'web',
			line: 5,
			params: { ports: '3000/tcp' },
			message: ''
		}
	],
	hidden_findings: 2,
	services: [
		{
			name: 'web',
			line: 2,
			image: 'ghcr.io/acme/web:1',
			command: ['serve', '--port', '3000'],
			command_hidden: false,
			variables: [
				{ name: 'API_KEY', secret: true, detected: 'looks', empty: false, value: null },
				{ name: 'LEVEL', secret: false, detected: null, empty: false, value: 'info' }
			],
			volumes: [{ source: 'shop--data', target: '/data', read_only: true }],
			ports: [3000],
			port: 3000,
			domains: ['shop.example'],
			suggested_domains: ['old.example'],
			probe_port: null,
			stop_grace_secs: null,
			deploy_strategy: 'blue-green',
			depends_on: ['db'],
			inferred: ['db']
		}
	],
	skipped: [],
	profiles: ['dev'],
	deploy_order: [['db'], ['web']],
	internal_network: false,
	env_files: [{ path: './web.env', required: true, supplied: false }],
	empty_volumes: { './media': false },
	host_paths: { '/srv/media': false }
};

const fields = () => ({
	...emptyComposeFields(),
	project: 'shop',
	services: { web: emptyServiceFields() }
});

const plan = (over: Record<string, unknown> = {}) =>
	render(ComposePlan, {
		props: {
			preview,
			fields: fields(),
			errors: {},
			stale: false,
			previewing: false,
			busy: false,
			error: null,
			onPreview: () => {},
			onForget: () => {},
			onCreate: () => {},
			...over
		}
	}).body;

/** The attributes of the button with this text. */
const button = (body: string, text: string) => new RegExp(`<button([^>]*)>(?:(?!</button>).)*${text}`, 's').exec(body)?.[1];

afterEach(() => {
	i18n.locale = 'en';
});

describe('ComposePlan', () => {
	it('shows each service with a secret switch and never a hidden value', () => {
		const body = plan();
		expect(body).toContain('ghcr.io/acme/web:1');
		expect(body).toContain('serve --port 3000');
		expect(body).toContain('shop--data');
		expect(body).toContain('read-only');
		expect(body).toMatch(/aria-label="Store API_KEY as a secret"[^>]*checked/);
		expect(body).not.toMatch(/aria-label="Store LEVEL as a secret"[^>]*checked/);
		expect(body).toContain('looks like a credential');
		expect(body).toContain('no port is opened on the server (3000/tcp)');
		expect(body).toContain('Use old.example');
		expect(body).toContain('2 more messages are not shown.');
	});

	it('asks for each path of the server, unchecked', () => {
		const body = plan();
		expect(body).toContain('Allow /srv/media');
		expect(body).toContain('Start ./media as an empty volume');
		expect(body.match(/type="checkbox"[^>]*checked/g)).toHaveLength(1); // API_KEY
	});

	it('creates only what was previewed', () => {
		expect(button(plan(), 'Create project')).not.toContain('disabled');
		expect(button(plan({ stale: true }), 'Create project')).toContain('disabled');
		expect(plan({ stale: true })).toContain('Something changed since this preview.');
		expect(button(plan({ preview: { ...preview, digest: null } }), 'Create project')).toContain('disabled');
	});

	it('puts blockers and conflicts first, and offers to forget old choices', () => {
		const blocked = {
			...preview,
			digest: null,
			blocked: true,
			conflicts: ['project `shop` already exists'],
			findings: [
				{ level: 'blocker', code: 'image-missing', service: 'api', line: 9, params: {}, message: '' },
				{ level: 'blocker', code: 'choice-unknown', service: null, line: null, params: { name: 'old' }, message: '' }
			]
		};
		const body = plan({ preview: blocked });
		expect(body).toContain('To fix before importing');
		expect(body).toContain('already exists');
		expect(body).toContain('the service has no image');
		expect(body).toContain('(line 9)');
		expect(body.indexOf('the service has no image')).toBeLessThan(body.indexOf('ghcr.io/acme/web:1'));
		expect(body).toContain('Forget the choices');
		expect(plan()).not.toContain('Forget the choices');
	});

	it('speaks Spanish', () => {
		i18n.locale = 'es';
		const body = plan();
		expect(body).toContain('Crear proyecto');
		expect(body).toContain('no se abre ningún puerto en el servidor');
	});
});

describe('ComposeForm', () => {
	it('asks for the env files and profiles the file names', () => {
		const props = { fields: fields(), errors: {}, nodes: [], busy: false, error: null, onPreview: () => {} };
		const before = render(ComposeForm, { props: { ...props, preview: null } }).body;
		expect(before).not.toContain('./web.env');
		expect(before).toContain('Preview');
		const after = render(ComposeForm, { props: { ...props, preview } }).body;
		expect(after).toContain('Contents of ./web.env');
		expect(after).toContain('dev');
		expect(after).toContain('Use the name in the file: store');
		expect(after).toContain('Update preview');
	});
});
