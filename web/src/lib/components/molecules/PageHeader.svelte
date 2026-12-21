<script lang="ts">
	import type { Snippet } from 'svelte';

	interface Props {
		title: string;
		subtitle?: string;
		actions?: Snippet;
		breadcrumbs?: { href: string; label: string }[];
	}

	let { title, subtitle, actions, breadcrumbs = [] }: Props = $props();
</script>

<svelte:head><title>{title} · Zefir</title></svelte:head>

<header>
	<div class="titles">
		{#if breadcrumbs.length}
			<nav aria-label="Breadcrumb" class="crumbs small">
				{#each breadcrumbs as crumb (crumb.href)}
					<a href={crumb.href}>{crumb.label}</a><span aria-hidden="true">/</span>
				{/each}
			</nav>
		{/if}
		<h1 class="break">{title}</h1>
		{#if subtitle}<p class="muted">{subtitle}</p>{/if}
	</div>
	{#if actions}<div class="row">{@render actions()}</div>{/if}
</header>

<style>
	header {
		display: flex;
		flex-wrap: wrap;
		align-items: flex-end;
		justify-content: space-between;
		gap: 0.75rem;
	}
	.titles {
		min-width: 0;
		display: flex;
		flex-direction: column;
		gap: 0.2rem;
	}
	.crumbs {
		display: flex;
		flex-wrap: wrap;
		gap: 0.35rem;
		color: var(--text-muted);
	}
</style>
