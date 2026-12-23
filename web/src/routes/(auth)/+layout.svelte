<script lang="ts">
	import LanguagePicker from '#lib/components/molecules/LanguagePicker.svelte';
	import { i18n } from '#lib/i18n/i18n.svelte.ts';

	let { children } = $props();
</script>

<div class="auth">
	<div class="card panel stack">
		<div class="brand">
			<svg viewBox="0 0 32 32" width="28" height="28" aria-hidden="true">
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
			<span>Zefir</span>
		</div>
		{@render children()}
		<LanguagePicker value={i18n.locale} onChange={(locale) => i18n.set(locale)} hint={false} />
	</div>
</div>

<style>
	.auth {
		min-height: 100vh;
		display: grid;
		place-items: center;
		padding: 1rem;
	}
	.panel {
		width: 100%;
		max-width: 26rem;
		padding: 1.5rem;
	}
	.brand {
		display: flex;
		align-items: center;
		gap: 0.6rem;
		font-size: 1.25rem;
		font-weight: 700;
	}
</style>
