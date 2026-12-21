// Editing model of the service form and its conversion to an API body.
//
// `PUT …/services/{service}` is a full replacement. Plain env values are never
// returned by the API, so existing variables are sent as `null` ("keep the
// current value") unless the user typed a new value.

import type { Service, ServiceBody, Tier } from './api/types.ts';
import { validateEnvKey, validateSlug } from './validation.ts';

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
	/** One argument per line; empty for none. */
	migrateCmd: string;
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
		migrateCmd: ''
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
		migrateCmd: (service.migrate_cmd ?? []).join('\n')
	};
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
	if (!body.image) errors.image = 'The image is required.';
	body.tier = draft.tier;

	if (draft.port.trim()) {
		const port = int(draft.port, 1, 65535);
		if (port === null) errors.port = 'Use a port between 1 and 65535.';
		else body.port = port;
	}

	const env: Record<string, string | null> = {};
	const seen = new Set<string>();
	draft.env.forEach((row, i) => {
		const key = row.key.trim();
		if (!key && !row.value && !row.existing) return;
		const keyError = validateEnvKey(key);
		if (keyError) errors[`env.${i}`] = keyError;
		else if (seen.has(key)) errors[`env.${i}`] = 'Duplicate variable.';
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
		errors.domains = 'Only public services (with a port) can have domains.';
	body.domains = [...new Set(domains)];

	if (draft.probeEnabled) {
		const p = draft.probe;
		const probe: NonNullable<ServiceBody['probe']> = { kind: p.kind };
		if (p.kind === 'http') {
			if (!p.path.startsWith('/')) errors['probe.path'] = "The path must start with '/'.";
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
			if (n === null) errors[`probe.${field}`] = `Use a whole number between ${min} and ${max}.`;
			else probe[field] = n;
		}
		if (!p.port.trim() && body.port === undefined)
			errors['probe.port'] = 'Internal services need a probe port.';
		body.probe = probe;
	}

	const grace = int(draft.stopGraceSecs || '20', 0, 3600);
	if (grace === null) errors.stopGraceSecs = 'Use a whole number of seconds (0-3600).';
	else body.stop_grace_secs = grace;

	const cmd = draft.migrateCmd
		.split('\n')
		.map((line) => line.trim())
		.filter(Boolean);
	if (cmd.length) body.migrate_cmd = cmd;

	return { body: Object.keys(errors).length ? null : body, errors };
}
