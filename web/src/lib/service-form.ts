// Editing model of the service form and its conversion to an API body.
//
// `PUT …/services/{service}` is a full replacement. Plain env values are never
// returned by the API, so existing variables are sent as `null` ("keep the
// current value") unless the user typed a new value.

import type { Service, ServiceBody, Tier, Volume } from './api/types.ts';
import { formatArgv, parseArgv, programHasWhitespace } from './argv.ts';
import { t } from './i18n/i18n.svelte.ts';
import { parseSlugList } from './nodes.ts';
import { validateEnvKey, validateSlug } from './validation.ts';

/** Where a service runs: the default node, one named node, or every node with all of some tags. */
export type PlacementKind = 'default' | 'node' | 'tags';

export interface PlacementDraft {
	kind: PlacementKind;
	node: string;
	/** Comma- or space-separated. */
	tags: string;
}

/** Reads the API form (`node:<name>`, `tags:a,b` or `null`). */
export function parsePlacement(placement: string | null | undefined): PlacementDraft {
	if (placement?.startsWith('node:')) return { kind: 'node', node: placement.slice(5), tags: '' };
	if (placement?.startsWith('tags:')) return { kind: 'tags', node: '', tags: placement.slice(5).split(',').join(', ') };
	return { kind: 'default', node: '', tags: '' };
}

/** Builds the API form of a placement draft; `null` is the default node. */
export function placementValue(draft: PlacementDraft): { value: string | null; error: string | null } {
	if (draft.kind === 'node') {
		const node = draft.node.trim();
		const error = validateSlug(node);
		return error ? { value: null, error } : { value: `node:${node}`, error: null };
	}
	if (draft.kind === 'tags') {
		const { values, error } = parseSlugList(draft.tags);
		if (error) return { value: null, error };
		if (!values.length) return { value: null, error: t('workloads.nameOneTag') };
		return { value: `tags:${values.join(',')}`, error: null };
	}
	return { value: null, error: null };
}

/** A placement for people: "default node", "node edge-1", "nodes tagged prod + arm64". */
export function describePlacement(placement: string | null | undefined): string {
	const draft = parsePlacement(placement);
	if (draft.kind === 'node') return t('workloads.placementNode', { node: draft.node });
	if (draft.kind === 'tags') return t('workloads.placementTags', { tags: draft.tags.split(', ').join(' + ') });
	return t('workloads.placementDefault');
}

export interface EnvRow {
	key: string;
	/** New value; '' on an existing variable keeps its current value. */
	value: string;
	/** The variable exists on the server (its value is unknown here). */
	existing: boolean;
}

export interface ServiceDraft {
	name: string;
	image: string;
	tier: Tier;
	/** '' for an internal service. */
	port: string;
	env: EnvRow[];
	secrets: string[];
	domains: string[];
	probeEnabled: boolean;
	probe: {
		kind: 'http' | 'tcp';
		path: string;
		port: string;
		intervalMs: string;
		timeoutMs: string;
		healthyThreshold: string;
		unhealthyThreshold: string;
	};
	stopGraceSecs: string;
	/**
	 * Migration argv: one shell-style line (`npm run migrate`) or one argument
	 * per line (see `argv.ts`); empty for none.
	 */
	migrateCmd: string;
	/** Container command (argv replacing the image's `CMD`), same format; empty keeps the image's. */
	command: string;
	/** One `source:target` per line, `:ro` appended when read-only. */
	volumes: string;
	placement: PlacementDraft;
}

export type DraftErrors = Partial<Record<string, string>>;

export function emptyDraft(): ServiceDraft {
	return {
		name: '',
		image: '',
		tier: 'normal',
		port: '',
		env: [],
		secrets: [],
		domains: [],
		probeEnabled: false,
		probe: {
			kind: 'http',
			path: '/',
			port: '',
			intervalMs: '5000',
			timeoutMs: '2000',
			healthyThreshold: '3',
			unhealthyThreshold: '3'
		},
		stopGraceSecs: '20',
		migrateCmd: '',
		command: '',
		volumes: '',
		placement: { kind: 'default', node: '', tags: '' }
	};
}

const str = (n: number | null | undefined): string => (n === null || n === undefined ? '' : String(n));

export function draftFromService(service: Service): ServiceDraft {
	const draft = emptyDraft();
	const probe = service.probe;
	return {
		...draft,
		name: service.name,
		image: service.image,
		tier: service.tier,
		port: str(service.port),
		env: service.env.map((key) => ({ key, value: '', existing: true })),
		secrets: [...service.secrets],
		domains: [...service.domains],
		probeEnabled: probe !== null,
		probe: probe
			? {
					kind: probe.kind,
					path: probe.path ?? '/',
					port: str(probe.port),
					intervalMs: str(probe.interval_ms),
					timeoutMs: str(probe.timeout_ms),
					healthyThreshold: str(probe.healthy_threshold),
					unhealthyThreshold: str(probe.unhealthy_threshold)
				}
			: draft.probe,
		stopGraceSecs: str(service.stop_grace_secs),
		migrateCmd: formatArgv(service.migrate_cmd),
		command: formatArgv(service.command),
		volumes: (service.volumes ?? []).map(formatVolume).join('\n'),
		placement: parsePlacement(service.placement)
	};
}

/** A volume in Compose's short syntax: `source:target`, `:ro` when read-only. */
export function formatVolume(volume: Volume): string {
	return `${volume.source}:${volume.target}${volume.read_only ? ':ro' : ''}`;
}

/**
 * Parses one `source:target[:ro|:rw]` line. The server checks the names, paths
 * and bind-mount policy; this only splits the line.
 */
export function parseVolume(line: string): Volume | null {
	const parts = line.split(':');
	let readOnly = false;
	if (parts.length === 3 && (parts[2] === 'ro' || parts[2] === 'rw')) {
		readOnly = parts[2] === 'ro';
		parts.pop();
	}
	if (parts.length !== 2) return null;
	const [source, target] = parts;
	if (!source || !target.startsWith('/')) return null;
	return { source, target, read_only: readOnly };
}

/** Reads an argv text box and checks what the server refuses. */
export function argvField(text: string): { argv: string[]; error: string | null } {
	const { argv, error } = parseArgv(text);
	if (error) return { argv, error: t('workloads.argvUnclosedQuote') };
	if (programHasWhitespace(argv)) return { argv, error: t('workloads.argvProgramSpaces', { program: argv[0] }) };
	return { argv, error: null };
}

function int(value: string, min: number, max: number): number | null {
	const v = value.trim();
	if (!/^\d+$/.test(v)) return null;
	const n = Number(v);
	return n >= min && n <= max ? n : null;
}

/**
 * Validates a draft and builds the request body. `create` requires a name and
 * concrete values for every variable.
 */
export function draftToBody(
	draft: ServiceDraft,
	mode: 'create' | 'update'
): { body: ServiceBody | null; errors: DraftErrors } {
	const errors: DraftErrors = {};
	const body: ServiceBody = { image: draft.image.trim() };

	if (mode === 'create') {
		const nameError = validateSlug(draft.name);
		if (nameError) errors.name = nameError;
		body.name = draft.name.trim();
	} else {
		body.name = draft.name;
	}
	if (!body.image) errors.image = t('workloads.imageRequired');
	body.tier = draft.tier;

	if (draft.port.trim()) {
		const port = int(draft.port, 1, 65535);
		if (port === null) errors.port = t('workloads.portRange');
		else body.port = port;
	}

	const env: Record<string, string | null> = {};
	const seen = new Set<string>();
	draft.env.forEach((row, i) => {
		const key = row.key.trim();
		if (!key && !row.value && !row.existing) return;
		const keyError = validateEnvKey(key);
		if (keyError) errors[`env.${i}`] = keyError;
		else if (seen.has(key)) errors[`env.${i}`] = t('workloads.duplicateVariable');
		seen.add(key);
		env[key] = row.existing && row.value === '' ? null : row.value;
	});
	body.env = env;

	const secrets = draft.secrets.map((s) => s.trim()).filter(Boolean);
	secrets.forEach((key, i) => {
		const keyError = validateEnvKey(key);
		if (keyError) errors[`secrets.${i}`] = keyError;
	});
	body.secrets = [...new Set(secrets)];

	const domains = draft.domains.map((d) => d.trim().toLowerCase()).filter(Boolean);
	if (domains.length && body.port === undefined && !errors.port)
		errors.domains = t('workloads.domainsNeedPort');
	body.domains = [...new Set(domains)];

	if (draft.probeEnabled) {
		const p = draft.probe;
		const probe: NonNullable<ServiceBody['probe']> = { kind: p.kind };
		if (p.kind === 'http') {
			if (!p.path.startsWith('/')) errors['probe.path'] = t('workloads.probePathSlash');
			probe.path = p.path;
		}
		const fields = [
			['port', p.port, 1, 65535],
			['interval_ms', p.intervalMs, 1, 86_400_000],
			['timeout_ms', p.timeoutMs, 1, 86_400_000],
			['healthy_threshold', p.healthyThreshold, 1, 1000],
			['unhealthy_threshold', p.unhealthyThreshold, 1, 1000]
		] as const;
		for (const [field, value, min, max] of fields) {
			if (!value.trim()) continue;
			const n = int(value, min, max);
			if (n === null) errors[`probe.${field}`] = t('workloads.wholeNumberRange', { min, max });
			else probe[field] = n;
		}
		if (!p.port.trim() && body.port === undefined)
			errors['probe.port'] = t('workloads.probePortRequired');
		body.probe = probe;
	}

	const grace = int(draft.stopGraceSecs || '20', 0, 3600);
	if (grace === null) errors.stopGraceSecs = t('workloads.graceRange');
	else body.stop_grace_secs = grace;

	const migrate = argvField(draft.migrateCmd);
	if (migrate.error) errors.migrateCmd = migrate.error;
	else if (migrate.argv.length) body.migrate_cmd = migrate.argv;

	// `[]` removes the command on an update; absent would keep the old one.
	const command = argvField(draft.command);
	if (command.error) errors.command = command.error;
	else if (command.argv.length || mode === 'update') body.command = command.argv;

	// Always sent, so clearing the field removes the volumes.
	const volumes: Volume[] = [];
	draft.volumes
		.split('\n')
		.map((line) => line.trim())
		.filter(Boolean)
		.forEach((line) => {
			const volume = parseVolume(line);
			if (volume) volumes.push(volume);
			else errors.volumes = t('workloads.volumeFormat', { line });
		});
	if (volumes.length || mode === 'update') body.volumes = volumes;

	// A new service without a placement runs on the default node; an update
	// always sends it (`null` removes it), since absent would keep the old one.
	const placement = placementValue(draft.placement);
	if (placement.error) errors.placement = placement.error;
	else if (placement.value !== null || mode === 'update') body.placement = placement.value;

	return { body: Object.keys(errors).length ? null : body, errors };
}
