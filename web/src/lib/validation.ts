// Client-side checks mirroring the server's rules (docs/api.md). The server
// stays authoritative; these only give earlier feedback.

export const PASSWORD_MIN = 12;
export const PASSWORD_MAX = 1024;

const USERNAME = /^[A-Za-z0-9._-]{1,64}$/;

/** Usernames are 1-64 characters of `[A-Za-z0-9._-]`. */
export function validateUsername(value: string): string | null {
	const v = value.trim();
	if (!v) return 'The username is required.';
	if (!USERNAME.test(v)) return 'Use 1-64 letters, digits, dots, dashes or underscores.';
	return null;
}

/** Passwords are 12-1024 characters. */
export function validatePassword(value: string): string | null {
	if (value.length < PASSWORD_MIN) return `Use at least ${PASSWORD_MIN} characters.`;
	if (value.length > PASSWORD_MAX) return `Use at most ${PASSWORD_MAX} characters.`;
	return null;
}

const SLUG = /^[a-z](?:[a-z0-9]|-(?!-))*$/;

/** Project and service names: 1-20 lowercase letters, digits and single dashes. */
export function validateSlug(value: string): string | null {
	const v = value.trim();
	if (!v) return 'The name is required.';
	if (v.length > 20) return 'Use at most 20 characters.';
	if (!SLUG.test(v) || v.endsWith('-'))
		return "Use lowercase letters, digits and single '-', starting with a letter and not ending with '-'.";
	return null;
}

const ENV_KEY = /^[A-Za-z_][A-Za-z0-9_]{0,127}$/;

/** Environment variable and secret keys: `[A-Za-z_][A-Za-z0-9_]*`, at most 128 characters. */
export function validateEnvKey(value: string): string | null {
	if (!value) return 'The name is required.';
	if (!ENV_KEY.test(value)) return 'Use letters, digits and _, not starting with a digit (at most 128).';
	return null;
}

export const DISPLAY_NAME_MAX = 64;

/**
 * Project display names: optional (empty clears it), otherwise 1-64
 * characters without control characters once trimmed.
 */
export function validateDisplayName(value: string): string | null {
	const v = value.trim();
	if ([...v].length > DISPLAY_NAME_MAX) return `Use at most ${DISPLAY_NAME_MAX} characters.`;
	// eslint-disable-next-line no-control-regex
	if (/[\u0000-\u001f\u007f-\u009f]/.test(v)) return 'Do not use line breaks or control characters.';
	return null;
}
