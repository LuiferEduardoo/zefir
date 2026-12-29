// Importing a Docker Compose file: the form's state, the request it becomes and
// the texts of the findings. The server decides everything about the file
// (docs/compose.md); nothing here reads YAML. The file and its values live only
// in the page's memory.

import type { ComposeBody, ComposeFinding, ComposePreview, ComposeServiceChoices } from './api/types.ts';
import { t, tv } from './i18n/i18n.svelte.ts';
import { validateDisplayName, validateSlug } from './validation.ts';

export const MAX_FILE_KIB = 256;
export const MAX_ENV_KIB = 64;

/** The decisions about one service, as typed. */
export interface ComposeServiceFields {
	/** Separated by spaces or commas. */
	domains: string;
	port: string;
	probePort: string;
	/** Variables whose storage the user chose. */
	secrets: Record<string, boolean>;
}

export interface ComposeFields {
	project: string;
	displayName: string;
	/** A node name, or `''` for the default node. */
	node: string;
	file: string;
	env: string;
	/** Contents by path, for the paths the file names. */
	envFiles: Record<string, string>;
	profiles: string[];
	services: Record<string, ComposeServiceFields>;
	emptyVolumes: string[];
	/** The paths of the server confirmed one by one. */
	hostPaths: string[];
}

export interface ComposeErrors {
	project?: string;
	displayName?: string;
	file?: string;
	env?: string;
	envFiles?: Record<string, string>;
	/** By service. */
	ports?: Record<string, { port?: string; probePort?: string }>;
}

export const emptyComposeFields = (): ComposeFields => ({
	project: '',
	displayName: '',
	node: '',
	file: '',
	env: '',
	envFiles: {},
	profiles: [],
	services: {},
	emptyVolumes: [],
	hostPaths: []
});

export const emptyServiceFields = (): ComposeServiceFields => ({
	domains: '',
	port: '',
	probePort: '',
	secrets: {}
});

/** `list` with or without `item`. */
export const toggled = (list: readonly string[], item: string, on: boolean): string[] =>
	on ? [...list.filter((x) => x !== item), item] : list.filter((x) => x !== item);

const bytes = (text: string): number => new TextEncoder().encode(text).length;

function tooLarge(text: string, max: number): string | undefined {
	return bytes(text) > max * 1024 ? t('compose.tooLarge', { max }) : undefined;
}

function portOf(text: string, min: number): { value?: number; error?: string } {
	const trimmed = text.trim();
	if (!trimmed) return {};
	const value = Number(trimmed);
	if (/^\d{1,5}$/.test(trimmed) && value >= min && value <= 65_535) return { value };
	return { error: t('compose.portInvalid', { min }) };
}

/** Validates the form and builds the request (`null` while there are errors). */
export function composeBody(fields: ComposeFields): { body: ComposeBody | null; errors: ComposeErrors } {
	const errors: ComposeErrors = {};
	const project = fields.project.trim();
	const projectError = validateSlug(project);
	if (projectError) errors.project = projectError;
	const displayNameError = validateDisplayName(fields.displayName);
	if (displayNameError) errors.displayName = displayNameError;

	const fileError = fields.file.trim() ? tooLarge(fields.file, MAX_FILE_KIB) : t('compose.fileRequired');
	if (fileError) errors.file = fileError;
	const envError = tooLarge(fields.env, MAX_ENV_KIB);
	if (envError) errors.env = envError;

	const envFiles: Record<string, string> = {};
	const envFileErrors: Record<string, string> = {};
	for (const [path, text] of Object.entries(fields.envFiles)) {
		if (!text) continue;
		envFiles[path] = text;
		const error = tooLarge(text, MAX_ENV_KIB);
		if (error) envFileErrors[path] = error;
	}
	if (Object.keys(envFileErrors).length) errors.envFiles = envFileErrors;

	const services: Record<string, ComposeServiceChoices> = {};
	const portErrors: NonNullable<ComposeErrors['ports']> = {};
	for (const [name, service] of Object.entries(fields.services)) {
		const choices: ComposeServiceChoices = {};
		const domains = service.domains.split(/[\s,]+/).filter(Boolean);
		if (domains.length) choices.domains = domains;
		const port = portOf(service.port, 1);
		const probePort = portOf(service.probePort, 0);
		if (port.error || probePort.error) portErrors[name] = { port: port.error, probePort: probePort.error };
		if (port.value !== undefined) choices.port = port.value;
		if (probePort.value !== undefined) choices.probe_port = probePort.value;
		if (Object.keys(service.secrets).length) choices.secrets = { ...service.secrets };
		if (Object.keys(choices).length) services[name] = choices;
	}
	if (Object.keys(portErrors).length) errors.ports = portErrors;

	if (Object.keys(errors).length) return { body: null, errors };

	const body: ComposeBody = { project, file: fields.file };
	const displayName = fields.displayName.trim();
	if (displayName) body.display_name = displayName;
	if (fields.node) body.node = fields.node;
	if (fields.env) body.env = fields.env;
	if (Object.keys(envFiles).length) body.env_files = envFiles;
	if (fields.profiles.length) body.profiles = [...fields.profiles].sort();
	if (Object.keys(services).length) body.services = services;
	if (fields.emptyVolumes.length) body.empty_volumes = [...fields.emptyVolumes].sort();
	if (fields.hostPaths.length) body.host_paths = [...fields.hostPaths].sort();
	return { body, errors };
}

/** Whether the form still asks for exactly what `previewed` asked for. */
export function isPreviewed(fields: ComposeFields, previewed: ComposeBody | null): boolean {
	return previewed !== null && JSON.stringify(composeBody(fields).body) === JSON.stringify(previewed);
}

/** What the file has no use for any more, from its `choice-unknown` findings. */
export const unknownChoices = (preview: ComposePreview): string[] =>
	preview.findings.filter((f) => f.code === 'choice-unknown').map((f) => f.params.name);

/** The form without the choices `unknown` names (a service, `service/VARIABLE`, a path or a profile). */
export function withoutChoices(fields: ComposeFields, unknown: readonly string[]): ComposeFields {
	const known = (name: string) => !unknown.includes(name);
	const keep = <T>(record: Record<string, T>, prefix = ''): Record<string, T> =>
		Object.fromEntries(Object.entries(record).filter(([key]) => known(prefix + key)));
	const services = Object.entries(keep(fields.services)).map(([name, service]) => [
		name,
		{ ...service, secrets: keep(service.secrets, `${name}/`) }
	]);
	return {
		...fields,
		envFiles: keep(fields.envFiles),
		profiles: fields.profiles.filter(known),
		services: Object.fromEntries(services),
		emptyVolumes: fields.emptyVolumes.filter(known),
		hostPaths: fields.hostPaths.filter(known)
	};
}

/** A finding in the current language; a code this dashboard does not know, in English. */
export function findingText(finding: ComposeFinding): string {
	const params = { ...finding.params };
	if (params.reason) params.reason = tv('compose.reason', params.reason);
	const text = tv('compose.finding', finding.code, () => '');
	if (!text) return finding.message;
	// `tv` takes no parameters.
	return text.replace(/\{(\w+)\}/g, (match, name: string) => params[name] ?? match);
}

/** `text` in parts; those between backticks are code. */
export const codeParts = (text: string): { text: string; code: boolean }[] =>
	text.split('`').map((part, i) => ({ text: part, code: i % 2 === 1 }));

/** Findings by where they are shown: blockers, about the file, and by service. */
export function sortFindings(preview: ComposePreview): {
	blockers: ComposeFinding[];
	file: ComposeFinding[];
	services: Record<string, ComposeFinding[]>;
} {
	const services: Record<string, ComposeFinding[]> = Object.fromEntries(preview.services.map((s) => [s.name, []]));
	const blockers: ComposeFinding[] = [];
	const file: ComposeFinding[] = [];
	for (const finding of preview.findings) {
		if (finding.level === 'blocker') blockers.push(finding);
		else ((finding.service !== null && services[finding.service]) || file).push(finding);
	}
	return { blockers, file, services };
}

/** Gives every service of `preview` its entry in the form, keeping what was typed. */
export function addServices(fields: ComposeFields, preview: ComposePreview): void {
	for (const { name } of preview.services) fields.services[name] ??= emptyServiceFields();
}
