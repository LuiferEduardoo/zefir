import { render } from 'svelte/server';
import { afterEach, describe, expect, it } from 'vitest';
import type { Instantiation, Service } from '../../api/types.ts';
import { instantiationProgress } from '../../catalog.ts';
import { i18n } from '../../i18n/i18n.svelte.ts';
import InstantiationResult from './InstantiationResult.svelte';

afterEach(() => {
	i18n.locale = 'en';
});

const service = (name: string, extra: Partial<Service> = {}): Service => ({
	id: `s-${name}`,
	project_id: 'p1',
	name,
	image: 'img:1',
	tier: 'normal',
	port: null,
	env: [],
	secrets: [],
	probe: null,
	stop_grace_secs: 20,
	migrate_cmd: null,
	domains: [],
	placement: null,
	volumes: [],
	desired_state: 'running',
	shed: false,
	created_at: 0,
	updated_at: 0,
	...extra
});

const result: Instantiation = {
	project: { id: 'p1', name: 'blog', display_name: 'WordPress', internal_network: true, created_at: 0 },
	services: [
		service('db', {
			connection: {
				scheme: 'mysql',
				host: 'db',
				port: 3306,
				username: 'wordpress',
				database: 'wordpress',
				params: null,
				url: 'mysql://wordpress:<password>@db:3306/wordpress',
				password_secret: 'MYSQL_PASSWORD',
				url_secret: 'DB_URL'
			}
		}),
		service('web')
	],
	secrets: [{ name: 'db_password', value: 's3cr3t-value', used_by: ['db/MYSQL_PASSWORD', 'web/WORDPRESS_DB_PASSWORD'] }],
	deploy_order: [['db'], ['web']]
};

const deployment = (status: 'succeeded' | 'failed' | 'probing') => ({
	id: `d-${status}`,
	service_id: 's',
	release_id: 'r',
	status,
	trigger: 'manual' as const,
	started_at: 0,
	finished_at: null,
	error: status === 'failed' ? 'probe timed out' : null
});

const onHideSecrets = () => {};

describe('InstantiationResult', () => {
	it('shows the secrets once with where they are used, and the connection URL', () => {
		const progress = instantiationProgress(result.deploy_order, {});
		const { body } = render(InstantiationResult, { props: { result, progress, showSecrets: true, onHideSecrets } });
		expect(body).toContain('shown only now');
		expect(body).toContain('s3cr3t-value');
		expect(body).toContain('db/MYSQL_PASSWORD, web/WORDPRESS_DB_PASSWORD');
		expect(body).toContain('mysql://wordpress:&lt;password>@db:3306/wordpress');
		expect(body).toContain('DB_URL');
		expect(body).toContain('waiting');
		expect(body).toContain('href="/projects/blog"');
		expect(body).toContain('href="/projects/blog/services/db"');
	});

	it('never shows the secrets again once hidden', () => {
		const progress = instantiationProgress(result.deploy_order, {});
		const { body } = render(InstantiationResult, { props: { result, progress, showSecrets: false, onHideSecrets } });
		expect(body).not.toContain('s3cr3t-value');
	});

	it('explains a stopped chain', () => {
		const progress = instantiationProgress(result.deploy_order, { db: deployment('failed') });
		const { body } = render(InstantiationResult, { props: { result, progress, showSecrets: false, onHideSecrets } });
		expect(body).toContain('probe timed out');
		expect(body).toContain('not deployed');
		expect(body).toContain('The deployment of db failed');
		expect(body).toContain('href="/deployments/d-failed"');
	});

	it('says when everything is deployed, in Spanish', () => {
		i18n.locale = 'es';
		const progress = instantiationProgress(result.deploy_order, {
			db: deployment('succeeded'),
			web: deployment('succeeded')
		});
		const { body } = render(InstantiationResult, { props: { result, progress, showSecrets: true, onHideSecrets } });
		expect(body).toContain('Todos los servicios están desplegados.');
		expect(body).toContain('se muestran solo ahora');
		expect(body).toContain('correcto');
	});
});
