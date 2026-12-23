<script lang="ts">
	import { t } from '../../i18n/i18n.svelte.ts';
	import type { Snippet } from 'svelte';
	import type { NavGroup } from '../../nav.ts';
	import { isItemActive } from '../../nav.ts';
	import type { LiveStatus } from '../../stores/live.svelte.ts';
	import type { ThemeMode } from '../../stores/theme.svelte.ts';
	import Button from '../atoms/Button.svelte';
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
	// "Signed in as {name}" around the bold username, in the current language.
	const signedIn = $derived(t('shell.signedInAs').split('{name}'));

	// Close the mobile menu after navigating.
	$effect(() => {
		void pathname;
		menuOpen = false;
	});
</script>

<svelte:window onkeydown={onKeydown} />

<a class="skip" href="#main">{t('shell.skipToContent')}</a>
<div class="shell">
	<header class="topbar">
		<a class="brand" href="/">
			<svg viewBox="0 0 32 32" width="22" height="22" aria-hidden="true">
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
			Zefir
		</a>
		<LiveIndicator status={live} />
		<button
			class="menu-toggle"
			aria-expanded={menuOpen}
			aria-controls="sidebar"
			bind:this={toggle}
			onclick={() => (menuOpen = !menuOpen)}
		>
			<span class="sr-only">{t('shell.menu')}</span>
			<Icon name={menuOpen ? 'close' : 'menu'} size={22} />
		</button>
	</header>

	<aside id="sidebar" class={{ open: menuOpen }}>
		<nav aria-label={t('shell.mainNav')}>
			{#each groups as group (group.id)}
				<div class="group">
					<h2 class="group-title" id="nav-{group.id}">{group.label}</h2>
					<ul aria-labelledby="nav-{group.id}">
						{#each group.items as item (item.href)}
							<li>
								<a href={item.href} aria-current={isItemActive(item, pathname) ? 'page' : undefined}>
									{#if item.icon}<Icon name={item.icon} />{/if}
									<span>{item.label}</span>
								</a>
							</li>
						{/each}
					</ul>
				</div>
			{/each}
		</nav>
		<div class="account">
			{#if version}
				<a class="version small" href="/settings/updates" title={t('shell.versionTitle')}>
					<span class="muted">Zefir <span class="mono">v{version}</span></span>
					{#if updateAvailable}<span class="update-badge">{t('shell.updateAvailable')}</span>{/if}
				</a>
			{/if}
			<span class="small muted truncate" title={t('shell.signedInAs', { name: username })}
				>{signedIn[0]}<strong>{username}</strong>{signedIn[1] ?? ''}</span
			>
			<div class="row">
				<Button size="sm" variant="ghost" onclick={onToggleTheme} title={t('shell.switchTheme')}>{themeLabel}</Button>
				<Button size="sm" onclick={onLogout}>{t('shell.signOut')}</Button>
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
		display: grid;
		grid-template-columns: var(--sidebar) minmax(0, 1fr);
		grid-template-rows: auto 1fr;
		grid-template-areas:
			'top top'
			'side main';
		min-height: 100vh;
	}
	.topbar {
		grid-area: top;
		display: flex;
		align-items: center;
		gap: 1rem;
		padding: 0.6rem 1rem;
		background: var(--surface);
		border-bottom: 1px solid var(--border);
		position: sticky;
		top: 0;
		z-index: 10;
	}
	.brand {
		display: inline-flex;
		align-items: center;
		gap: 0.5rem;
		font-weight: 700;
		color: var(--text);
		margin-right: auto;
	}
	.brand:hover {
		text-decoration: none;
	}
	.menu-toggle {
		display: none;
		background: none;
		border: 1px solid var(--border);
		border-radius: var(--radius-sm);
		color: var(--text);
		padding: 0.2rem;
		cursor: pointer;
	}
	aside {
		grid-area: side;
		display: flex;
		flex-direction: column;
		justify-content: space-between;
		gap: 1rem;
		padding: 1rem 0.75rem;
		border-right: 1px solid var(--border);
		background: var(--surface);
		position: sticky;
		top: 3.1rem;
		height: calc(100vh - 3.1rem);
		overflow-y: auto;
	}
	nav {
		display: flex;
		flex-direction: column;
		gap: 0.9rem;
	}
	.group-title {
		margin: 0 0 0.3rem;
		padding: 0 0.7rem;
		font-size: 0.7rem;
		font-weight: 700;
		letter-spacing: 0.06em;
		text-transform: uppercase;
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
	nav a {
		position: relative;
		display: flex;
		align-items: center;
		gap: 0.6rem;
		padding: 0.45rem 0.7rem;
		border-radius: var(--radius-sm);
		color: var(--text-muted);
	}
	nav a:hover {
		background: var(--surface-2);
		color: var(--text);
		text-decoration: none;
	}
	nav a:focus-visible {
		outline: 2px solid var(--accent);
		outline-offset: 1px;
	}
	nav a[aria-current='page'] {
		background: var(--accent-soft);
		color: var(--accent);
		font-weight: 600;
	}
	nav a[aria-current='page']::before {
		content: '';
		position: absolute;
		left: -0.75rem;
		top: 0.35rem;
		bottom: 0.35rem;
		width: 3px;
		border-radius: 0 3px 3px 0;
		background: var(--accent);
	}
	.version {
		display: flex;
		align-items: center;
		flex-wrap: wrap;
		gap: 0.4rem;
		color: var(--text);
	}
	.version:hover {
		text-decoration: none;
	}
	.version:hover .muted {
		color: var(--text);
	}
	.update-badge {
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
		gap: 0.5rem;
		border-top: 1px solid var(--border);
		padding-top: 0.75rem;
	}
	main {
		grid-area: main;
		padding: 1.5rem;
		min-width: 0;
		display: flex;
		flex-direction: column;
		gap: 1.25rem;
		max-width: 1400px;
		width: 100%;
	}
	@media (max-width: 760px) {
		.shell {
			grid-template-columns: minmax(0, 1fr);
			grid-template-areas:
				'top'
				'main';
		}
		.menu-toggle {
			display: inline-flex;
		}
		aside {
			display: none;
			position: fixed;
			top: 3.1rem;
			left: 0;
			right: 0;
			height: auto;
			max-height: calc(100vh - 3.1rem);
			z-index: 9;
			border-bottom: 1px solid var(--border);
			box-shadow: var(--shadow);
		}
		aside.open {
			display: flex;
		}
		main {
			padding: 1rem;
		}
	}
</style>
