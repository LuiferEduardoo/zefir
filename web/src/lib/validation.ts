// Client-side checks mirroring the server's rules (docs/api.md). The server
// stays authoritative; these only give earlier feedback.

import { t } from './i18n/i18n.svelte.ts';

export const PASSWORD_MIN = 12;
export const PASSWORD_MAX = 1024;

const USERNAME = /^[A-Za-z0-9._-]{1,64}$/;

/** Usernames are 1-64 characters of `[A-Za-z0-9._-]`. */
export function validateUsername(value: string): string | null {
	const v = value.trim();
	if (!v) return t('shell.usernameRequired');
	if (!USERNAME.test(v)) return t('shell.usernameInvalid');
	return null;
}

/** Passwords are 12-1024 characters. */
export function validatePassword(value: string): string | null {
	if (value.length < PASSWORD_MIN) return t('shell.useAtLeastChars', { min: PASSWORD_MIN });
	if (value.length > PASSWORD_MAX) return t('shell.useAtMostChars', { max: PASSWORD_MAX });
	return null;
}

const SLUG = /^[a-z](?:[a-z0-9]|-(?!-))*$/;

/** Project and service names: 1-20 lowercase letters, digits and single dashes. */
export function validateSlug(value: string): string | null {
	const v = value.trim();
	if (!v) return t('shell.nameRequired');
	if (v.length > 20) return t('shell.useAtMostChars', { max: 20 });
	if (!SLUG.test(v) || v.endsWith('-'))
		return t('shell.slugInvalid');
	return null;
}

const ENV_KEY = /^[A-Za-z_][A-Za-z0-9_]{0,127}$/;

/** Environment variable and secret keys: `[A-Za-z_][A-Za-z0-9_]*`, at most 128 characters. */
export function validateEnvKey(value: string): string | null {
	if (!value) return t('shell.nameRequired');
	if (!ENV_KEY.test(value)) return t('shell.envKeyInvalid');
	return null;
}

export const DISPLAY_NAME_MAX = 64;

/**
 * Project display names: optional (empty clears it), otherwise 1-64
 * characters without control characters once trimmed.
 */
export function validateDisplayName(value: string): string | null {
	const v = value.trim();
	if ([...v].length > DISPLAY_NAME_MAX) return t('shell.useAtMostChars', { max: DISPLAY_NAME_MAX });
	// eslint-disable-next-line no-control-regex
	if (/[\u0000-\u001f\u007f-\u009f]/.test(v)) return t('shell.displayNameControlChars');
	return null;
}
