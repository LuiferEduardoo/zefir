<script lang="ts">
	import { t } from '../../i18n/i18n.svelte.ts';
	import type { Snippet } from 'svelte';
	import type { NavGroup } from '../../nav.ts';
	import { isItemActive } from '../../nav.ts';
	import type { LiveStatus } from '../../stores/live.svelte.ts';
	import type { ThemeMode } from '../../stores/theme.svelte.ts';
	import Icon from '../atoms/Icon.svelte';
	import LiveIndicator from '../molecules/LiveIndicator.svelte';

	interface Props {
		/** The sidebar sections. */
		groups: readonly NavGroup[];
		pathname: string;
		/** The running Zefir version; `null` while unknown. */
		version?: string | null;
		/** A newer release can be installed (links to Settings → Updates). */
		updateAvailable?: boolean;
		username: string;
		live: LiveStatus;
		/** Show only the icons of the sidebar (wide screens). */
		collapsed?: boolean;
		onToggleCollapsed: () => void;
		theme: ThemeMode;
		onToggleTheme: () => void;
		onLogout: () => void;
		children: Snippet;
	}

	let {
		groups,
		pathname,
		version = null,
		updateAvailable = false,
		username,
		live,
		collapsed = false,
		onToggleCollapsed,
		theme,
		onToggleTheme,
		onLogout,
		children
	}: Props = $props();

	let menuOpen = $state(false);
	let toggle = $state<HTMLButtonElement>();

	// Escape closes the small-screen menu and gives the focus back to its button.
	function onKeydown(event: KeyboardEvent) {
		if (event.key !== 'Escape' || !menuOpen) return;
		menuOpen = false;
		toggle?.focus();
	}
	const themeLabel = $derived(
		theme === 'system' ? t('shell.themeSystem') : theme === 'light' ? t('shell.themeLight') : t('shell.themeDark')
	);
	const themeIcon = $derived(theme === 'system' ? 'monitor' : theme === 'light' ? 'sun' : 'moon');
	const collapseLabel = $derived(collapsed ? t('shell.sidebarExpand') : t('shell.sidebarCollapse'));

	// Close the mobile menu after navigating.
	$effect(() => {
		void pathname;
		menuOpen = false;
	});
</script>

<svelte:window onkeydown={onKeydown} />

{#snippet brand()}
	<a class="brand" href="/" title={collapsed ? 'Zefir' : undefined}>
		<svg viewBox="0 0 32 32" width="24" height="24" aria-hidden="true">
			<rect width="32" height="32" rx="7" fill="var(--accent)" />
			<path
				d="M9 10h14l-11 12h11"
				fill="none"
				stroke="var(--accent-contrast)"
				stroke-width="3"
				stroke-linecap="round"
				stroke-linejoin="round"
			/>
		</svg>
		<span class="label">Zefir</span>
	</a>
{/snippet}

<a class="skip" href="#main">{t('shell.skipToContent')}</a>
<div class={['shell', { collapsed }]}>
	<!-- Small screens only: on wide ones the sidebar holds all of this. -->
	<header class="topbar">
		<button
			class="menu-toggle icon-button"
			aria-expanded={menuOpen}
			aria-controls="sidebar"
			bind:this={toggle}
			onclick={() => (menuOpen = !menuOpen)}
		>
			<span class="sr-only">{t('shell.menu')}</span>
			<Icon name={menuOpen ? 'close' : 'menu'} size={20} />
		</button>
		{@render brand()}
		<LiveIndicator status={live} />
	</header>

	<!-- A pointer shortcut; the keyboard has Escape and the menu button. -->
	<div class={['backdrop', { open: menuOpen }]} aria-hidden="true" onclick={() => (menuOpen = false)}></div>

	<aside id="sidebar" class={{ open: menuOpen }}>
		<div class="head">
			{@render brand()}
			<button
				class="collapse-toggle icon-button"
				aria-label={collapseLabel}
				title={collapseLabel}
				aria-controls="sidebar"
				onclick={onToggleCollapsed}
			>
				<Icon name="panel" />
			</button>
		</div>
		<nav aria-label={t('shell.mainNav')}>
			{#each groups as group (group.id)}
				<div class="group">
					<h2 class="group-title" id="nav-{group.id}">{group.label}</h2>
					<ul aria-labelledby="nav-{group.id}">
						{#each group.items as item (item.href)}
							<li>
								<a
									class="item"
									href={item.href}
									aria-current={isItemActive(item, pathname) ? 'page' : undefined}
									title={collapsed ? item.label : undefined}
								>
									{#if item.icon}<Icon name={item.icon} />{/if}
									<span class="label">{item.label}</span>
								</a>
							</li>
						{/each}
					</ul>
				</div>
			{/each}
		</nav>
		<div class="account">
			<div class="live-row"><LiveIndicator status={live} /></div>
			{#if version}
				<a class="item" href="/settings/updates" title={t('shell.versionTitle')}>
					<Icon name="tag" />
					<span class="label">Zefir <span class="mono">v{version}</span></span>
					{#if updateAvailable}
						<span class="update-badge"><span class="label">{t('shell.updateAvailable')}</span></span>
					{/if}
				</a>
			{/if}
			<button class="item" onclick={onToggleTheme} title={collapsed ? themeLabel : t('shell.switchTheme')}>
				<Icon name={themeIcon} />
				<span class="label">{themeLabel}</span>
			</button>
			<div class="user">
				<span class="item" title={t('shell.signedInAs', { name: username })}>
					<Icon name="user" />
					<strong class="label truncate">{username}</strong>
				</span>
				<button class="icon-button" onclick={onLogout} aria-label={t('shell.signOut')} title={t('shell.signOut')}>
					<Icon name="logout" />
				</button>
			</div>
		</div>
	</aside>

	<main id="main">
		{@render children()}
	</main>
</div>

<style>
	.skip {
		position: absolute;
		left: -999px;
	}
	.skip:focus {
		left: 0.5rem;
		top: 0.5rem;
		z-index: 20;
		background: var(--surface);
		padding: 0.4rem 0.6rem;
	}
	.shell {
		--topbar: 3.25rem;
		display: grid;
		grid-template-columns: var(--sidebar) minmax(0, 1fr);
		min-height: 100vh;
		transition: grid-template-columns 0.18s ease;
	}
	.topbar,
	.backdrop {
		display: none;
	}
	.brand {
		display: inline-flex;
		align-items: center;
		gap: 0.5rem;
		font-size: 1.05rem;
		font-weight: 700;
		color: var(--text);
		margin-right: auto;
	}
	.brand:hover {
		text-decoration: none;
	}
	.icon-button {
		flex: none;
		display: inline-flex;
		align-items: center;
		justify-content: center;
		width: 2.2rem;
		height: 2.2rem;
		padding: 0;
		background: none;
		border: 0;
		border-radius: var(--radius-sm);
		color: var(--text-muted);
		cursor: pointer;
	}
	.icon-button:hover {
		background: var(--surface-2);
		color: var(--text);
	}
	aside {
		display: flex;
		flex-direction: column;
		border-right: 1px solid var(--border);
		background: var(--surface);
		position: sticky;
		top: 0;
		height: 100vh;
		height: 100dvh;
		min-width: 0;
	}
	/* The logo, every icon and the live dot are centered on the middle of the
	   collapsed sidebar, so they line up and stay put when it collapses. */
	.head {
		display: flex;
		align-items: center;
		gap: 0.5rem;
		padding: 0.85rem 0.75rem 0.85rem 1.3rem;
	}
	nav {
		flex: 1;
		min-height: 0;
		overflow: hidden auto;
		scrollbar-width: thin;
		display: flex;
		flex-direction: column;
		gap: 1rem;
		padding: 0.25rem 0.75rem 1rem;
	}
	.group {
		position: relative;
	}
	.group-title {
		margin: 0 0 0.3rem;
		padding: 0 0.75rem;
		font-size: 0.7rem;
		font-weight: 700;
		letter-spacing: 0.06em;
		text-transform: uppercase;
		white-space: nowrap;
		color: var(--text-muted);
	}
	ul {
		list-style: none;
		margin: 0;
		padding: 0;
		display: flex;
		flex-direction: column;
		gap: 0.15rem;
	}
	/* One row of the sidebar: a page, the version, the theme or the user. */
	.item {
		position: relative;
		display: flex;
		align-items: center;
		gap: 0.7rem;
		width: 100%;
		min-width: 0;
		min-height: 2.2rem;
		padding: 0.35rem 0.75rem;
		border: 0;
		border-radius: var(--radius-sm);
		background: none;
		font: inherit;
		text-align: left;
		white-space: nowrap;
		color: var(--text-muted);
	}
	button.item {
		cursor: pointer;
	}
	a.item:hover,
	button.item:hover {
		background: var(--surface-2);
		color: var(--text);
		text-decoration: none;
	}
	.item:focus-visible,
	.icon-button:focus-visible {
		outline-offset: -2px;
	}
	.item[aria-current='page'] {
		background: var(--accent-soft);
		color: var(--accent);
		font-weight: 600;
	}
	.item[aria-current='page']::before {
		content: '';
		position: absolute;
		left: -0.75rem;
		top: 0.35rem;
		bottom: 0.35rem;
		width: 3px;
		border-radius: 0 3px 3px 0;
		background: var(--accent);
	}
	.update-badge {
		margin-left: auto;
		padding: 0.05rem 0.45rem;
		border-radius: 999px;
		font-size: 0.72rem;
		font-weight: 600;
		background: var(--accent-soft);
		color: var(--accent);
	}
	.account {
		display: flex;
		flex-direction: column;
		gap: 0.15rem;
		border-top: 1px solid var(--border);
		padding: 0.6rem 0.75rem;
		font-size: 0.9rem;
	}
	/* The badge does not fit beside the version: let it wrap below. */
	.account a.item {
		flex-wrap: wrap;
		row-gap: 0.1rem;
	}
	.account .update-badge {
		margin-left: 1.9rem;
	}
	.live-row {
		position: relative;
		padding: 0.35rem 1.05rem;
		white-space: nowrap;
	}
	.live-row :global(.live) {
		gap: 1rem;
	}
	.user {
		display: flex;
		align-items: center;
	}
	.user .item {
		color: var(--text);
	}
	main {
		padding: 1.5rem;
		min-width: 0;
		display: flex;
		flex-direction: column;
		gap: 1.25rem;
		max-width: 1400px;
		width: 100%;
	}

	/* Collapsed to icons. Labels stay in the accessibility tree. */
	@media (min-width: 761px) {
		.shell.collapsed {
			grid-template-columns: var(--sidebar-collapsed) minmax(0, 1fr);
		}
		.collapsed .label,
		.collapsed .group-title,
		.collapsed .live-row :global(.small) {
			position: absolute;
			width: 1px;
			height: 1px;
			margin: -1px;
			padding: 0;
			overflow: hidden;
			clip-path: inset(50%);
		}
		.collapsed .head,
		.collapsed .user {
			flex-direction: column;
		}
		/* A scrollbar would push the icons off center; it still scrolls. */
		.collapsed nav {
			scrollbar-width: none;
		}
		.collapsed .head {
			padding-inline: 0;
		}
		.collapsed .brand {
			position: relative;
			margin: 0;
		}
		.collapsed .item {
			justify-content: center;
			padding-inline: 0;
		}
		.collapsed .live-row {
			display: flex;
			justify-content: center;
			padding-inline: 0;
		}
		.collapsed .group + .group {
			border-top: 1px solid var(--border);
			padding-top: 1rem;
		}
		/* The update badge becomes a dot on the version icon. */
		.collapsed .account .update-badge {
			position: absolute;
			top: 0.35rem;
			right: 0.4rem;
			width: 0.5rem;
			height: 0.5rem;
			margin: 0;
			padding: 0;
			background: var(--accent);
		}
	}

	/* Small screens: a top bar, and the sidebar as a drawer below it. */
	@media (max-width: 760px) {
		.shell {
			grid-template-columns: minmax(0, 1fr);
			grid-template-rows: auto 1fr;
		}
		.topbar {
			display: flex;
			align-items: center;
			gap: 0.6rem;
			height: var(--topbar);
			padding: 0 1rem 0 0.6rem;
			background: var(--surface);
			border-bottom: 1px solid var(--border);
			position: sticky;
			top: 0;
			z-index: 10;
		}
		.head,
		.live-row {
			display: none;
		}
		aside {
			position: fixed;
			top: var(--topbar);
			left: 0;
			width: min(18rem, 85vw);
			height: calc(100vh - var(--topbar));
			height: calc(100dvh - var(--topbar));
			z-index: 9;
			visibility: hidden;
			transform: translateX(-100%);
			transition:
				transform 0.18s ease,
				visibility 0.18s;
		}
		aside.open {
			visibility: visible;
			transform: none;
		}
		nav {
			padding-top: 1rem;
		}
		.backdrop.open {
			display: block;
			position: fixed;
			inset: var(--topbar) 0 0;
			z-index: 8;
			background: rgb(0 0 0 / 45%);
		}
		main {
			padding: 1rem;
		}
	}
	@media (prefers-reduced-motion: reduce) {
		.shell,
		aside {
			transition: none;
		}
	}
</style>
