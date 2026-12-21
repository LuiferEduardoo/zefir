import { redirect } from '@sveltejs/kit';
import { session } from '#lib/stores/session.svelte.ts';
import type { PageLoad } from './$types';

export const load: PageLoad = async () => {
	const state = await session.ensure();
	if (state === 'authenticated') redirect(307, '/');
	if (state === 'anonymous') redirect(307, '/login');
};
