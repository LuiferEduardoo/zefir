<script lang="ts">
	import { t } from '../../i18n/i18n.svelte.ts';
	import type { Snippet } from 'svelte';
	import type { NavItem } from '../../nav.ts';
	import { isActive } from '../../nav.ts';
	import type { LiveStatus } from '../../stores/live.svelte.ts';
	import type { ThemeMode } from '../../stores/theme.svelte.ts';
	import Button from '../atoms/Button.svelte';
	import LiveIndicator from '../molecules/LiveIndicator.svelte';

	interface Props {
		nav: readonly NavItem[];
		pathname: string;
		username: string;
		live: LiveStatus;
		theme: ThemeMode;
		onToggleTheme: () => void;
		onLogout: () => void;
		children: Snippet;
	}

	let { nav, pathname, username, live, theme, onToggleTheme, onLogout, children }: Props = $props();

	let menuOpen = $state(false);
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
			onclick={() => (menuOpen = !menuOpen)}
		>
			<span class="sr-only">{t('shell.menu')}</span>
			<svg viewBox="0 0 24 24" width="22" height="22" aria-hidden="true">
				<path d="M4 7h16M4 12h16M4 17h16" stroke="currentColor" stroke-width="2" stroke-linecap="round" />
			</svg>
		</button>
	</header>

	<aside id="sidebar" class={{ open: menuOpen }}>
		<nav aria-label={t('shell.mainNav')}>
			<ul>
				{#each nav as item (item.href)}
					<li>
						<a href={item.href} aria-current={isActive(item.href, pathname) ? 'page' : undefined}>{item.label}</a>
					</li>
				{/each}
			</ul>
		</nav>
		<div class="account">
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
	ul {
		list-style: none;
		margin: 0;
		padding: 0;
		display: flex;
		flex-direction: column;
		gap: 0.15rem;
	}
	nav a {
		display: block;
		padding: 0.45rem 0.7rem;
		border-radius: var(--radius-sm);
		color: var(--text);
	}
	nav a:hover {
		background: var(--surface-2);
		text-decoration: none;
	}
	nav a[aria-current='page'] {
		background: var(--accent-soft);
		color: var(--accent);
		font-weight: 600;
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
