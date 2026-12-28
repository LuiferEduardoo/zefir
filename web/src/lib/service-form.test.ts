import { afterEach, describe, expect, it } from 'vitest';
import type { Service } from './api/types.ts';
import { i18n } from './i18n/i18n.svelte.ts';
import {
	emptySource,
	formatBuildArgs,
	parseBuildArgs,
	pickInstallation,
	pickRepository,
	sourceFromService,
	sourceToBody,
	validateRepoPath,
	describePlacement,
	draftFromService,
	draftToBody,
	emptyDraft,
	formatVolume,
	parseVolume,
	parsePlacement,
	placementValue
} from './service-form.ts';

const service: Service = {
	id: 's1',
	project_id: 'p1',
	name: 'api',
	image: 'ghcr.io/acme/api:1.4.0',
	tier: 'normal',
	port: 8080,
	env: ['RUST_LOG', 'MODE'],
	secrets: ['DATABASE_URL'],
	probe: {
		kind: 'http',
		path: '/healthz',
		port: null,
		interval_ms: 5000,
		timeout_ms: 2000,
		healthy_threshold: 3,
		unhealthy_threshold: 3
	},
	stop_grace_secs: 20,
	migrate_cmd: ['./api', 'migrate'],
	domains: ['api.example.com'],
	placement: 'tags:arm64,prod',
	volumes: [
		{ source: 'pgdata', target: '/var/lib/data', read_only: false },
		{ source: '/etc/localtime', target: '/etc/localtime', read_only: true }
	],
	desired_state: 'running',
	shed: false,
	created_at: 0,
	updated_at: 0
};

describe('service form', () => {
	it('round-trips a service, keeping unknown env values with null', () => {
		const { body, errors } = draftToBody(draftFromService(service), 'update');
		expect(errors).toEqual({});
		expect(body).toEqual({
			name: 'api',
			image: 'ghcr.io/acme/api:1.4.0',
			tier: 'normal',
			port: 8080,
			env: { RUST_LOG: null, MODE: null },
			secrets: ['DATABASE_URL'],
			domains: ['api.example.com'],
			probe: {
				kind: 'http',
				path: '/healthz',
				interval_ms: 5000,
				timeout_ms: 2000,
				healthy_threshold: 3,
				unhealthy_threshold: 3
			},
			stop_grace_secs: 20,
			migrate_cmd: ['./api', 'migrate'],
			command: [],
			placement: 'tags:arm64,prod',
			volumes: [
				{ source: 'pgdata', target: '/var/lib/data', read_only: false },
				{ source: '/etc/localtime', target: '/etc/localtime', read_only: true }
			],
			// An update always says where the image comes from.
			source: { type: 'image' }
		});
	});

	it('splits a one-line migration command into arguments (the npm run trap)', () => {
		const draft = { ...emptyDraft(), name: 'api', image: 'node:22', migrateCmd: 'npm run migrations:run:prod' };
		expect(draftToBody(draft, 'create').body?.migrate_cmd).toEqual(['npm', 'run', 'migrations:run:prod']);
		const lines = { ...draft, migrateCmd: './api\nmigrate --to latest\n' };
		expect(draftToBody(lines, 'create').body?.migrate_cmd).toEqual(['./api', 'migrate --to latest']);
	});

	it('refuses a program with spaces and an unclosed quote', () => {
		const draft = { ...emptyDraft(), name: 'api', image: 'node:22', migrateCmd: 'npm run x\n--verbose' };
		const result = draftToBody(draft, 'create');
		expect(result.body).toBeNull();
		expect(result.errors.migrateCmd).toContain('"npm run x"');
		expect(draftToBody({ ...draft, migrateCmd: "sh -c 'echo" }, 'create').errors.migrateCmd).toBe('A quote is not closed.');
	});

	it('sends the container command, and [] on update to remove it', () => {
		const draft = { ...emptyDraft(), name: 'api', image: 'node:22', command: `sh -c 'exec server --port "$PORT"'` };
		expect(draftToBody(draft, 'create').body?.command).toEqual(['sh', '-c', 'exec server --port "$PORT"']);
		expect(draftToBody({ ...draft, command: '' }, 'create').body).not.toHaveProperty('command');
		const withCommand = { ...service, command: ['sh', '-c', "echo 'hi there'"] };
		const edited = draftFromService(withCommand);
		expect(draftToBody(edited, 'update').body?.command).toEqual(withCommand.command);
		expect(draftToBody({ ...edited, command: ' ' }, 'update').body?.command).toEqual([]);
	});

	it('parses and formats volumes in the short syntax', () => {
		expect(parseVolume('pgdata:/data')).toEqual({ source: 'pgdata', target: '/data', read_only: false });
		expect(parseVolume('/srv/a:/a:ro')).toEqual({ source: '/srv/a', target: '/a', read_only: true });
		expect(parseVolume('/srv/a:/a:rw')).toEqual({ source: '/srv/a', target: '/a', read_only: false });
		for (const bad of ['pgdata', ':/data', 'pgdata:data', 'a:/b:c', 'a:/b:ro:x']) expect(parseVolume(bad)).toBeNull();
		expect(formatVolume({ source: '/srv/a', target: '/a', read_only: true })).toBe('/srv/a:/a:ro');
		expect(formatVolume({ source: 'v', target: '/a' })).toBe('v:/a');
	});

	it('sends volumes, and an empty list on update so they can be removed', () => {
		const draft = { ...emptyDraft(), name: 'db', image: 'postgres:17', volumes: 'pgdata:/data\n\n /srv/x:/x:ro ' };
		expect(draftToBody(draft, 'create').body?.volumes).toEqual([
			{ source: 'pgdata', target: '/data', read_only: false },
			{ source: '/srv/x', target: '/x', read_only: true }
		]);
		const cleared = { ...draftFromService(service), volumes: '' };
		expect(draftToBody(cleared, 'update').body?.volumes).toEqual([]);
		const bad = { ...draft, volumes: 'nonsense' };
		expect(draftToBody(bad, 'create').errors.volumes).toContain('nonsense');
	});

	it('sends typed values, drops removed variables and adds new ones', () => {
		const draft = draftFromService(service);
		draft.env = [
			{ key: 'RUST_LOG', value: 'debug', existing: true },
			{ key: 'NEW', value: '', existing: false }
		];
		expect(draftToBody(draft, 'update').body?.env).toEqual({ RUST_LOG: 'debug', NEW: '' });
	});

	it('builds an internal service without probe or domains', () => {
		const draft = { ...emptyDraft(), name: 'db', image: 'postgres:17' };
		expect(draftToBody(draft, 'create')).toEqual({
			body: { name: 'db', image: 'postgres:17', tier: 'normal', env: {}, secrets: [], domains: [], stop_grace_secs: 20 },
			errors: {}
		});
	});

	it('reports invalid fields', () => {
		const draft = {
			...emptyDraft(),
			name: 'Bad Name',
			port: '70000',
			domains: ['x.example.com'],
			env: [
				{ key: '1BAD', value: 'x', existing: false },
				{ key: 'OK', value: 'a', existing: false },
				{ key: 'OK', value: 'b', existing: false }
			],
			stopGraceSecs: '-1'
		};
		const { body, errors } = draftToBody(draft, 'create');
		expect(body).toBeNull();
		expect(Object.keys(errors).sort()).toEqual(['env.0', 'env.2', 'image', 'name', 'port', 'stopGraceSecs']);
	});

	it('sends domains with a path', () => {
		const draft = {
			...emptyDraft(),
			name: 'w',
			image: 'w:1',
			port: '80',
			domains: [' Example.com/API ', 'example.com/api', 'example.com', '']
		};
		expect(draftToBody(draft, 'create').body?.domains).toEqual(['example.com/api', 'example.com']);
		const saved = draftFromService({ ...service, domains: ['example.com/api'] });
		expect(draftToBody(saved, 'update').body?.domains).toEqual(['example.com/api']);
	});

	it('requires a port for domains and internal probes', () => {
		const draft = { ...emptyDraft(), name: 'w', image: 'w:1', domains: ['w.example.com'], probeEnabled: true };
		draft.probe = { ...draft.probe, kind: 'tcp' };
		const { errors } = draftToBody(draft, 'create');
		expect(errors.domains).toBeDefined();
		expect(errors['probe.port']).toBeDefined();
	});

	it('removes the placement of an updated service set back to the default node', () => {
		const draft = draftFromService(service);
		draft.placement = { kind: 'default', node: '', tags: '' };
		expect(draftToBody(draft, 'update').body?.placement).toBeNull();
		const created = draftToBody({ ...draft, name: 'new' }, 'create').body;
		expect(created && 'placement' in created).toBe(false);
	});

	it('validates the placement', () => {
		const draft = { ...emptyDraft(), name: 'w', image: 'w:1' };
		draft.placement = { kind: 'node', node: 'Edge', tags: '' };
		expect(draftToBody(draft, 'create').errors.placement).toBeDefined();
		draft.placement = { kind: 'tags', node: '', tags: ' , ' };
		expect(draftToBody(draft, 'create').errors.placement).toBe('Name at least one tag.');
		draft.placement = { kind: 'node', node: 'edge-1', tags: '' };
		expect(draftToBody(draft, 'create').body?.placement).toBe('node:edge-1');
	});
});

describe('placement', () => {
	it('round-trips the API form', () => {
		expect(parsePlacement(null)).toEqual({ kind: 'default', node: '', tags: '' });
		expect(parsePlacement('node:edge-1')).toEqual({ kind: 'node', node: 'edge-1', tags: '' });
		expect(parsePlacement('tags:arm64,prod')).toEqual({ kind: 'tags', node: '', tags: 'arm64, prod' });
		for (const value of ['node:edge-1', 'tags:arm64,prod'])
			expect(placementValue(parsePlacement(value))).toEqual({ value, error: null });
		expect(placementValue(parsePlacement(null))).toEqual({ value: null, error: null });
	});

	it('describes placements for people', () => {
		expect(describePlacement(null)).toBe('default node');
		expect(describePlacement('node:edge-1')).toBe('node edge-1');
		expect(describePlacement('tags:arm64,prod')).toBe('nodes tagged arm64 + prod');
	});
});

describe('service form in Spanish', () => {
	afterEach(() => {
		i18n.locale = 'en';
	});

	it('describes placements and reports errors in Spanish', () => {
		i18n.locale = 'es';
		expect(describePlacement(null)).toBe('nodo predeterminado');
		expect(describePlacement('node:edge-1')).toBe('nodo edge-1');
		const { errors } = draftToBody({ ...emptyDraft(), name: 'api', port: '70000' }, 'create');
		expect(errors.image).toBe('La imagen es obligatoria.');
		expect(errors.port).toBe('Se requiere un puerto entre 1 y 65535.');
	});
});

const githubService: Service = {
	...service,
	image: 'zefir-build/shop/web:0123456789ab',
	source: {
		type: 'github',
		app_id: 'app-1',
		installation_id: 42,
		repository: 'acme/web',
		repository_id: 7,
		branch: 'main',
		dockerfile: 'apps/web/Dockerfile',
		context: 'apps/web',
		build_args: { NODE_ENV: 'production', B: 'x=y' },
		build_secrets: ['NPM_TOKEN'],
		auto_deploy: false
	}
};

describe('GitHub source', () => {
	afterEach(() => {
		i18n.locale = 'en';
	});

	const picked = () => {
		const source = emptySource('github');
		pickInstallation(source, { id: 42, appId: 'app-1' });
		pickRepository(source, { id: 7, full_name: 'acme/web', default_branch: 'trunk', private: true });
		return source;
	};

	it('creates a service from GitHub without an image', () => {
		const draft = { ...emptyDraft('github'), name: 'web', source: picked() };
		const { body, errors } = draftToBody(draft, 'create');
		expect(errors).toEqual({});
		expect(body?.image).toBe('');
		expect(body?.source).toEqual({
			type: 'github',
			app_id: 'app-1',
			installation_id: 42,
			repository: 'acme/web',
			repository_id: 7,
			branch: 'trunk',
			build_args: {},
			build_secrets: [],
			auto_deploy: true
		});
	});

	it('still requires an image for an image service, and sends no source on creation', () => {
		const { errors } = draftToBody({ ...emptyDraft(), name: 'api' }, 'create');
		expect(errors.image).toBe('The image is required.');
		const { body } = draftToBody({ ...emptyDraft(), name: 'api', image: 'nginx' }, 'create');
		expect(body && 'source' in body).toBe(false);
	});

	it('asks for an installation, a repository and a branch', () => {
		const { body, errors } = draftToBody({ ...emptyDraft('github'), name: 'web' }, 'create');
		expect(body).toBeNull();
		expect(errors['source.installation']).toBe('Choose an installation.');
		expect(errors['source.repository']).toBe('Choose a repository.');
		expect(errors['source.branch']).toBe('Choose a branch.');
		expect(errors.image).toBeUndefined();
	});

	it('picking an installation forgets the repository and the branch', () => {
		const source = picked();
		pickInstallation(source, { id: 43, appId: 'app-2' });
		expect(source).toMatchObject({ installationId: 43, appId: 'app-2', repository: '', repositoryId: null, branch: '' });
	});

	it('round-trips an existing source, defaults shown empty', () => {
		const draft = draftFromService(githubService);
		expect(draft.source).toEqual({
			kind: 'github',
			appId: 'app-1',
			installationId: 42,
			repository: 'acme/web',
			repositoryId: 7,
			branch: 'main',
			// `<context>/Dockerfile` is the default.
			dockerfile: '',
			context: 'apps/web',
			buildArgs: 'B=x=y\nNODE_ENV=production',
			buildSecrets: ['NPM_TOKEN'],
			autoDeploy: false
		});
		const { body, errors } = draftToBody(draft, 'update');
		expect(errors).toEqual({});
		expect(body?.source).toEqual({
			type: 'github',
			app_id: 'app-1',
			installation_id: 42,
			repository: 'acme/web',
			repository_id: 7,
			branch: 'main',
			context: 'apps/web',
			build_args: { B: 'x=y', NODE_ENV: 'production' },
			build_secrets: ['NPM_TOKEN'],
			auto_deploy: false
		});
	});

	it('keeps a Dockerfile that is not the default, and the root context empty', () => {
		const source = sourceFromService({ ...githubService.source!, dockerfile: 'docker/web.Dockerfile', context: '.' } as Service['source']);
		expect(source.dockerfile).toBe('docker/web.Dockerfile');
		expect(source.context).toBe('');
		expect(sourceFromService(undefined).kind).toBe('image');
		expect(sourceFromService({ type: 'image' }).kind).toBe('image');
	});

	it('switches a GitHub service back to images on update', () => {
		const draft = draftFromService(githubService);
		draft.source.kind = 'image';
		expect(draftToBody(draft, 'update').body?.source).toEqual({ type: 'image' });
	});

	it('validates paths, build arguments and build secrets', () => {
		const source = picked();
		source.dockerfile = '../Dockerfile';
		source.context = '/srv';
		source.buildArgs = 'GOOD=1\nnot an arg';
		source.buildSecrets = ['NPM_TOKEN', 'bad key'];
		const { source: body, errors } = sourceToBody(source);
		expect(body).toBeNull();
		expect(Object.keys(errors).sort()).toEqual([
			'source.buildArgs',
			'source.buildSecrets.1',
			'source.context',
			'source.dockerfile'
		]);
		expect(errors['source.buildArgs']).toBe('Use KEY=value: not an arg');
	});

	it('parses and formats build arguments', () => {
		expect(parseBuildArgs('A=1\n\n  B = two=2 \n')).toEqual({ args: { A: '1', B: ' two=2' }, error: null });
		expect(parseBuildArgs('A=1\nA=2').error).toBe('The build argument A appears twice.');
		expect(formatBuildArgs({ Z: '1', A: '' })).toBe('A=\nZ=1');
		expect(validateRepoPath('')).toBeNull();
		expect(validateRepoPath('apps/web')).toBeNull();
		expect(validateRepoPath('apps//web')).not.toBeNull();
		expect(validateRepoPath('apps/web/')).not.toBeNull();
	});

	it('explains errors in Spanish', () => {
		i18n.locale = 'es';
		const { errors } = sourceToBody(emptySource('github'));
		expect(errors['source.repository']).toBe('Hay que elegir un repositorio.');
	});
});
