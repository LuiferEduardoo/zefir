// GitHub sources: the notices GitHub's redirects carry back to Settings →
// Git sources, the installation picker's options and the manifest form.

import type { GithubApp, GithubManifest } from './api/types.ts';
import { t, type MessageKey } from './i18n/i18n.svelte.ts';

export interface GithubNotice {
	tone: 'success' | 'warning' | 'danger';
	message: string;
}

const REASONS: Record<string, MessageKey> = {
	'invalid-state': 'git.reasonInvalidState',
	'github-refused': 'git.reasonGithubRefused',
	'already-connected': 'git.reasonAlreadyConnected',
	'missing-code': 'git.reasonMissingCode',
	'missing-installation': 'git.reasonMissingInstallation'
};

/** The reason of a failed redirect, for people; a generic text for unknown ones. */
function reasonText(reason: string | null): string {
	return t(reason && REASONS[reason] ? REASONS[reason] : 'git.reasonUnknown');
}

/**
 * The notice of `?github=connected|installed|unverified|error&reason=…`;
 * `null` without the parameter (or an unknown outcome).
 */
export function parseGithubNotice(params: Pick<URLSearchParams, 'get'>): GithubNotice | null {
	const outcome = params.get('github');
	const reason = params.get('reason');
	switch (outcome) {
		case 'connected':
			return { tone: 'success', message: t('git.noticeConnected') };
		case 'installed':
			return { tone: 'success', message: t('git.noticeInstalled') };
		case 'unverified':
			return { tone: 'warning', message: `${t('git.noticeUnverified')} ${reasonText(reason)}` };
		case 'error':
			return { tone: 'danger', message: `${t('git.noticeError')} ${reasonText(reason)}` };
		default:
			return null;
	}
}

/** An installation the service form can build from. */
export interface InstallationOption {
	/** GitHub's installation id. */
	id: number;
	/** Zefir's id of its App. */
	appId: string;
	/** "acme (Organization)", plus "suspended" when it is. */
	label: string;
	suspended: boolean;
}

/** Every installation of every App, by account. */
export function installationOptions(apps: readonly GithubApp[]): InstallationOption[] {
	return apps
		.flatMap((app) =>
			app.installations.map((i) => ({
				id: i.id,
				appId: app.id,
				label: i.suspended
					? t('git.installationSuspendedLabel', { account: i.account })
					: i.account,
				suspended: i.suspended
			}))
		)
		.sort((a, b) => a.label.localeCompare(b.label));
}

/**
 * Submits the App manifest to GitHub: a top-level form `POST` with one field
 * `manifest` (JSON), as GitHub's manifest flow requires.
 */
export function submitManifest(manifest: GithubManifest, doc: Document = document): void {
	const form = doc.createElement('form');
	form.method = 'post';
	form.action = manifest.post_url;
	form.style.display = 'none';
	const field = doc.createElement('input');
	field.type = 'hidden';
	field.name = 'manifest';
	field.value = JSON.stringify(manifest.manifest);
	form.appendChild(field);
	doc.body.appendChild(form);
	form.submit();
}
