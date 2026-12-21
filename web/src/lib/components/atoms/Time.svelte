<script lang="ts">
	import { formatRelative, formatTimestamp, isoTime } from '../../format.ts';
	import { clock } from '../../stores/clock.svelte.ts';

	interface Props {
		/** Unix milliseconds. */
		at: number | null | undefined;
		/** Show the absolute timestamp instead of a relative time. */
		absolute?: boolean;
	}

	let { at, absolute = false }: Props = $props();
</script>

{#if at === null || at === undefined}
	<span class="muted">—</span>
{:else}
	<time datetime={isoTime(at)} title={formatTimestamp(at)}>
		{absolute ? formatTimestamp(at) : formatRelative(at, clock.now)}
	</time>
{/if}
