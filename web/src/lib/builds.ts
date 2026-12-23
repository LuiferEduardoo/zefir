// Build helpers: status tones, the log stream's `end` event, commit text.

import type { Build, BuildLogEnd, BuildStatus } from './api/types.ts';
import { BUILD_STATUSES } from './api/types.ts';
import type { Tone } from './components/atoms/tone.ts';

const TERMINAL: readonly BuildStatus[] = ['succeeded', 'failed', 'cancelled'];

/** A build that will not change any more. */
export const isBuildTerminal = (status: BuildStatus): boolean => TERMINAL.includes(status);

/** Whether any of `builds` is still queued or running. */
export const anyBuildRunning = (builds: readonly Pick<Build, 'status'>[]): boolean =>
	builds.some((b) => !isBuildTerminal(b.status));

export function buildTone(status: BuildStatus): Tone {
	if (status === 'succeeded') return 'success';
	if (status === 'failed') return 'danger';
	if (status === 'cancelled') return 'neutral';
	return 'info';
}

function isBuildStatus(value: unknown): value is BuildStatus {
	return typeof value === 'string' && (BUILD_STATUSES as readonly string[]).includes(value);
}

/** Parses the `end` event of `GET /builds/{id}/logs`; malformed fields become `null`. */
export function parseBuildEnd(data: string): BuildLogEnd {
	let obj: Record<string, unknown> = {};
	try {
		const value: unknown = JSON.parse(data);
		if (value && typeof value === 'object' && !Array.isArray(value)) obj = value as Record<string, unknown>;
	} catch {
		// Malformed: every field unknown.
	}
	return {
		status: isBuildStatus(obj.status) ? obj.status : null,
		error: typeof obj.error === 'string' && obj.error ? obj.error : null,
		rollout_id: typeof obj.rollout_id === 'string' && obj.rollout_id ? obj.rollout_id : null
	};
}

/** Parses a `log` event of a build log: its line, or `null` when malformed. */
export function parseBuildLine(data: string): string | null {
	try {
		const value: unknown = JSON.parse(data);
		if (value && typeof value === 'object' && typeof (value as { line?: unknown }).line === 'string')
			return (value as { line: string }).line;
	} catch {
		// Malformed: skipped.
	}
	return null;
}

/** The first line of a commit message (its subject), trimmed; '' without one. */
export function commitSubject(message: string | null | undefined): string {
	return (message ?? '').split(/\r?\n/, 1)[0].trim();
}

/** `https://github.com/<owner/name>`. */
export function repositoryUrl(repository: string): string {
	return `https://github.com/${repository.split('/').map(encodeURIComponent).join('/')}`;
}

/** A commit's page on GitHub. */
export function commitUrl(repository: string, sha: string): string {
	return `${repositoryUrl(repository)}/commit/${encodeURIComponent(sha)}`;
}

/** How long a build ran (or has been running), in ms; `null` before it started. */
export function buildDuration(build: Pick<Build, 'started_at' | 'finished_at'>, now: number): number | null {
	if (build.started_at === null) return null;
	return Math.max(0, (build.finished_at ?? now) - build.started_at);
}
