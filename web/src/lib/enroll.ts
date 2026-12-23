// Enrollment tokens: the creation form and the install command shown once.
//
// The token is a secret: callers keep the created token in component state only
// (never in a store or browser storage) and drop it once the dialog closes.

import type { CreatedEnrollToken, EnrollToken, EnrollTokenBody } from './api/types.ts';
import { t } from './i18n/i18n.svelte.ts';
import { parseSlugList } from './nodes.ts';
import { validateSlug } from './validation.ts';

/** The server accepts a lifetime of 60 s to 24 h (`ttl_secs`). */
export const TTL_MIN_MINUTES = 1;
export const TTL_MAX_MINUTES = 24 * 60;
export const TTL_DEFAULT_MINUTES = 15;

export interface EnrollDraft {
	/** '' lets the agent choose its name. */
	name: string;
	/** Comma- or space-separated; '' lets the agent choose its tags. */
	tags: string;
	/** Minutes before the token expires. */
	ttlMinutes: string;
}

export const emptyEnrollDraft = (): EnrollDraft => ({ name: '', tags: '', ttlMinutes: String(TTL_DEFAULT_MINUTES) });

/** Validates the form and builds the body of `POST /nodes/enroll-tokens`. */
export function enrollBody(draft: EnrollDraft): { body: EnrollTokenBody | null; errors: Record<string, string> } {
	const errors: Record<string, string> = {};
	const body: EnrollTokenBody = {};
	const name = draft.name.trim();
	if (name) {
		const error = validateSlug(name);
		if (error) errors.name = error;
		body.name = name;
	}
	const tags = parseSlugList(draft.tags);
	if (tags.error) errors.tags = tags.error;
	if (tags.values.length) body.tags = tags.values;
	const ttl = draft.ttlMinutes.trim();
	const minutes = /^\d+$/.test(ttl) ? Number(ttl) : NaN;
	if (!(minutes >= TTL_MIN_MINUTES && minutes <= TTL_MAX_MINUTES))
		errors.ttlMinutes = t('ops.enroll.ttlError', { min: TTL_MIN_MINUTES, max: TTL_MAX_MINUTES });
	else body.ttl_secs = minutes * 60;
	return { body: Object.keys(errors).length ? null : body, errors };
}

/** Stands for the Control Plane's gRPC address when the server does not know it. */
export const CP_URL_PLACEHOLDER = 'https://<control-plane>:8444';

/**
 * The command that enrolls a node with a created token. Without
 * `grpc.server_names` the server returns no URL nor command: the command then
 * carries a placeholder to replace (`complete: false`).
 */
export function installCommand(created: CreatedEnrollToken): { command: string; complete: boolean } {
	if (created.install_command) return { command: created.install_command, complete: true };
	return {
		command: `zefir-agent enroll --cp ${created.grpc_url ?? CP_URL_PLACEHOLDER} --token ${created.token} --ca-sha256 ${created.ca_sha256}`,
		complete: false
	};
}

/** Whether a listed token can still enroll a node at `now`. */
export const isUsable = (token: { used_at: number | null; expires_at: number }, now: number): boolean =>
	token.used_at === null && token.expires_at > now;

/** The listed metadata of a created token, without the token and its install command. */
export function tokenMetadata(created: CreatedEnrollToken): EnrollToken {
	return {
		id: created.id,
		node_name: created.node_name,
		tags: created.tags,
		created_by: created.created_by,
		created_at: created.created_at,
		expires_at: created.expires_at,
		used_at: created.used_at,
		node_id: created.node_id
	};
}
