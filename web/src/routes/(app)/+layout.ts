import { redirect } from '@sveltejs/kit';
import { loginUrl, session } from '#lib/stores/session.svelte.ts';
import type { LayoutLoad } from './$types';

// Every page under (app) needs a session.
export const load: LayoutLoad = async ({ url }) => {
	const state = await session.ensure();
	if (state === 'setup') redirect(307, '/setup');
	if (state === 'anonymous') redirect(307, loginUrl(url));
};
