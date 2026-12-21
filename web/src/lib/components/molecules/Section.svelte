<script lang="ts">
	import type { Snippet } from 'svelte';

	interface Props {
		title: string;
		actions?: Snippet;
		children: Snippet;
	}

	let { title, actions, children }: Props = $props();
</script>

<section class="card stack">
	<div class="head">
		<h2>{title}</h2>
		{#if actions}<div class="row">{@render actions()}</div>{/if}
	</div>
	{@render children()}
</section>

<style>
	.head {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		justify-content: space-between;
		gap: 0.5rem;
	}
	section {
		gap: 0.75rem;
	}
</style>
