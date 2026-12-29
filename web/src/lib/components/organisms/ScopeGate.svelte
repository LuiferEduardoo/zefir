<script lang="ts">
	import type { Snippet } from 'svelte';
	import type { Scope } from '../../api/types.ts';
	import { t } from '../../i18n/i18n.svelte.ts';
	import { requiredScope } from '../../nav.ts';
	import Notice from '../molecules/Notice.svelte';
	import PageHeader from '../molecules/PageHeader.svelte';

	interface Props {
		pathname: string;
		/** Whether the user holds a scope (`session.can`). */
		can: (scope: Scope) => boolean;
		/** The page: not mounted (so it asks the server for nothing) without its scope. */
		children: Snippet;
	}

	let { pathname, can, children }: Props = $props();
</script>

{#if can(requiredScope(pathname))}
	{@render children()}
{:else}
	<PageHeader title={t('shell.adminNeededTitle')} />
	<Notice>{t('shell.adminNeeded')}</Notice>
{/if}
