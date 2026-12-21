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
