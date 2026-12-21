import { redirect } from '@sveltejs/kit';
import { safeNext, session } from '#lib/stores/session.svelte.ts';
import type { PageLoad } from './$types';

export const load: PageLoad = async ({ url }) => {
	const state = await session.ensure();
	if (state === 'setup') redirect(307, '/setup');
	if (state === 'authenticated') redirect(307, safeNext(url.searchParams.get('next')));
	return { next: safeNext(url.searchParams.get('next')) };
};
