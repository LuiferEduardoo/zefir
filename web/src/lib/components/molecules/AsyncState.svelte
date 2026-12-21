<script lang="ts">
	import type { Snippet } from 'svelte';
	import { ApiError } from '../../api/client.ts';
	import Spinner from '../atoms/Spinner.svelte';
	import Notice from './Notice.svelte';

	interface Props {
		loading: boolean;
		error: unknown;
		/** Shown instead of the error for `503` (no agent / monitoring disabled). */
		unavailable?: string;
		children: Snippet;
	}

	let { loading, error, unavailable, children }: Props = $props();

	const message = $derived(
		error === null || error === undefined
			? null
			: error instanceof ApiError && error.status === 503 && unavailable
				? unavailable
				: error instanceof Error
					? error.message
					: String(error)
	);
	const is503 = $derived(error instanceof ApiError && error.status === 503 && !!unavailable);
</script>

{#if message}
	<Notice tone={is503 ? 'info' : 'danger'}>{message}</Notice>
{:else if loading}
	<Spinner />
{:else}
	{@render children()}
{/if}
