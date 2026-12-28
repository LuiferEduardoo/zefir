// The signed-in principal and the API instance bound to it.
//
// The API client reads the CSRF token from the current session and, on any
// `401`, forgets the session: the app layout then sends the user to /login.

import { ApiError, createClient } from '../api/client.ts';
import { makeApi } from '../api/endpoints.ts';
import type { Principal, Scope } from '../api/types.ts';
import { allows } from '../scopes.ts';

/** Outcome of `session.ensure()`. */
export type SessionState = 'authenticated' | 'anonymous' | 'setup';

class Session {
	/** The current principal, or null when signed out. */
	principal = $state<Principal | null>(null);
	/** True once a request failed with `401` (the session expired or was revoked). */
	expired = $state(false);

	get username(): string {
		return this.principal?.user?.username ?? this.principal?.token?.name ?? '';
	}

	get csrfToken(): string | null {
		return this.principal?.csrf_token ?? null;
	}

	/**
	 * Whether the user may do what needs `scope`: the one check pages use to
	 * show an action. Hiding is a convenience; the server decides.
	 */
	can(scope: Scope): boolean {
		return allows(this.principal?.scopes ?? [], scope);
	}

	set(principal: Principal): void {
		this.principal = principal;
		this.expired = false;
	}

	clear(): void {
		this.principal = null;
	}

	/** Called by the API client on `401`. */
	expire(): void {
		if (this.principal) this.expired = true;
		this.principal = null;
	}

	/**
	 * Resolves the current session: reuses the known principal, otherwise asks
	 * the server, and tells a signed-out visitor whether first-run setup is due.
	 */
	async ensure(): Promise<SessionState> {
		if (this.principal) return 'authenticated';
		try {
			this.set(await api.auth.session());
			return 'authenticated';
		} catch (error) {
			if (!(error instanceof ApiError) || error.status !== 401) throw error;
		}
		const status = await api.auth.status();
		return status.setup_required ? 'setup' : 'anonymous';
	}
}

export const session = new Session();

export const api = makeApi(
	createClient({
		getCsrfToken: () => session.csrfToken,
		onUnauthorized: () => session.expire()
	})
);

/**
 * A safe post-login destination: only same-origin absolute paths, never the
 * auth pages themselves.
 */
export function safeNext(next: string | null | undefined): string {
	if (!next || !next.startsWith('/') || next.startsWith('//') || next.startsWith('/\\')) return '/';
	if (/^\/(login|setup)(\/|\?|$)/.test(next)) return '/';
	return next;
}

/** `/login?next=<path>` for a page that needs a session. */
export function loginUrl(url: { pathname: string; search: string }): string {
	const next = url.pathname + url.search;
	return next === '/' ? '/login' : `/login?next=${encodeURIComponent(next)}`;
}
