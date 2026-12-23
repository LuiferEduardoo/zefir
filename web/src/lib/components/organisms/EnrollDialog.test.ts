import { render } from 'svelte/server';
import { afterEach, describe, expect, it } from 'vitest';
import type { CreatedEnrollToken } from '../../api/types.ts';
import { CP_URL_PLACEHOLDER, emptyEnrollDraft } from '../../enroll.ts';
import { i18n } from '../../i18n/i18n.svelte.ts';
import EnrollDialog from './EnrollDialog.svelte';

const noop = () => {};
/** The markup without Svelte's hydration comments. */
const text = (html: string) => html.replace(/<!--[^]*?-->/g, '');

const created: CreatedEnrollToken = {
	id: 't1',
	node_name: 'edge-2',
	tags: [],
	created_by: null,
	created_at: 0,
	expires_at: 900_000,
	used_at: null,
	node_id: null,
	token: 'zfe_secret',
	ca_sha256: 'cafe',
	grpc_url: null,
	install_command: null,
	note: 'shown once'
};

const props = { open: true, errors: {}, busy: false, error: null, onSubmit: noop, onClose: noop };

afterEach(() => {
	i18n.locale = 'en';
});

describe('EnrollDialog', () => {
	it('asks for the token options first', () => {
		const { body } = render(EnrollDialog, { props: { ...props, draft: emptyEnrollDraft(), created: null } });
		expect(body).toContain('Node name');
		expect(body).toContain('Create token');
		expect(body).not.toContain('zefir-agent enroll');
	});

	it('shows the install command once, with a copy button and the placeholder warning', () => {
		const { body } = render(EnrollDialog, { props: { ...props, draft: emptyEnrollDraft(), created } });
		expect(body).toContain('Install command for edge-2');
		expect(body).toContain(`zefir-agent enroll --cp ${CP_URL_PLACEHOLDER.replace('<', '&lt;')}`);
		expect(body).toContain('zfe_secret');
		expect(body).toContain('Copy');
		expect(body).toContain('shown only once');
		expect(body).toContain('grpc.server_names');
		expect(text(body)).toContain('(<code>grpc.server_names</code> is not set): replace <code>--cp</code> with');
		expect(text(body)).toContain('where <code>zefir-agent</code> is installed.');
	});

	it('speaks Spanish, keeping the code in place', () => {
		i18n.locale = 'es';
		const { body } = render(EnrollDialog, { props: { ...props, draft: emptyEnrollDraft(), created } });
		expect(body).toContain('Comando de instalación para edge-2');
		expect(text(body)).toContain('(<code>grpc.server_names</code> no está definido): reemplazar <code>--cp</code> por');
		expect(text(body)).toContain('donde está instalado <code>zefir-agent</code>.');
		const form = render(EnrollDialog, { props: { ...props, draft: emptyEnrollDraft(), created: null } }).body;
		expect(form).toContain('Nombre del nodo');
		expect(form).toContain('Crear token');
	});

	it('does not warn when the server knows its address', () => {
		const known = {
			...created,
			grpc_url: 'https://cp.example.com:8444',
			install_command: 'zefir-agent enroll --cp https://cp.example.com:8444 --token zfe_secret --ca-sha256 cafe'
		};
		const { body } = render(EnrollDialog, { props: { ...props, draft: emptyEnrollDraft(), created: known } });
		expect(body).toContain('https://cp.example.com:8444');
		expect(body).not.toContain('grpc.server_names');
	});
});
