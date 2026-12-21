<script lang="ts">
	import type { NavItem } from '../../nav.ts';

	interface Props {
		items: readonly NavItem[];
		pathname: string;
		label: string;
	}

	let { items, pathname, label }: Props = $props();
</script>

<nav aria-label={label}>
	{#each items as item (item.href)}
		<a href={item.href} aria-current={pathname === item.href ? 'page' : undefined}>{item.label}</a>
	{/each}
</nav>

<style>
	nav {
		display: flex;
		gap: 0.25rem;
		border-bottom: 1px solid var(--border);
		overflow-x: auto;
	}
	a {
		padding: 0.45rem 0.8rem;
		color: var(--text-muted);
		border-bottom: 2px solid transparent;
		white-space: nowrap;
	}
	a:hover {
		color: var(--text);
		text-decoration: none;
	}
	a[aria-current='page'] {
		color: var(--accent);
		border-bottom-color: var(--accent);
		font-weight: 600;
	}
</style>
