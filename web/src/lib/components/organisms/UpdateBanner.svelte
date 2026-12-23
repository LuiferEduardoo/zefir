<script lang="ts">
	import type { UpdateStatus } from '../../api/types.ts';
	import { t } from '../../i18n/i18n.svelte.ts';
	import { bannerFor } from '../../updates.ts';

	interface Props {
		status: UpdateStatus | null;
	}

	let { status }: Props = $props();

	const banner = $derived(bannerFor(status));
</script>

{#if banner}
	<div class="banner" role="status">
		<span>{t(banner.key, { version: banner.version })}</span>
		<a href="/settings/updates">{t('updates.bannerLink')}</a>
	</div>
{/if}

<style>
	.banner {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		justify-content: space-between;
		gap: 0.5rem 1rem;
		margin-bottom: 1rem;
		padding: 0.55rem 0.8rem;
		border-radius: var(--radius-sm);
		background: var(--info-soft);
		color: var(--text);
		border: 1px solid var(--border);
	}
	a {
		font-weight: 600;
	}
</style>
