<script lang="ts">
	import type { Template } from '../../api/types.ts';
	import { categoryLabel, localized } from '../../catalog.ts';
	import { i18n, t } from '../../i18n/i18n.svelte.ts';
	import Badge from '../atoms/Badge.svelte';
	import TemplateLogo from '../atoms/TemplateLogo.svelte';

	interface Props {
		/** The templates to show (already filtered). */
		templates: readonly Template[];
	}

	let { templates }: Props = $props();
</script>

{#if templates.length === 0}
	<p class="muted small">{t('catalog.noMatch')}</p>
{:else}
	<ul class="cards">
		{#each templates as template (template.id)}
			<li>
				<a class="card tile" href="/catalog/{encodeURIComponent(template.id)}">
					<span class="head">
						{#if template.logo_url}<TemplateLogo src={template.logo_url} />{/if}
						<span class="title">
							<strong class="break">{template.name}</strong>
							<Badge tone="accent">{categoryLabel(template.category)}</Badge>
						</span>
					</span>
					<span class="small description">{localized(template.description, i18n.locale)}</span>
					<span class="small muted">
						{template.needs_domain ? t('catalog.needsDomain') : t('catalog.internalOnly')}
					</span>
				</a>
			</li>
		{/each}
	</ul>
{/if}

<style>
	.cards {
		list-style: none;
		margin: 0;
		padding: 0;
		display: grid;
		gap: 1rem;
		grid-template-columns: repeat(auto-fill, minmax(min(100%, 240px), 1fr));
	}
	.tile {
		height: 100%;
		display: flex;
		flex-direction: column;
		gap: 0.4rem;
		color: var(--text);
	}
	.tile:hover {
		border-color: var(--accent);
		text-decoration: none;
	}
	.head {
		display: flex;
		align-items: center;
		gap: 0.65rem;
	}
	.title {
		flex: 1 1 auto;
		min-width: 0;
		display: flex;
		align-items: flex-start;
		justify-content: space-between;
		flex-wrap: wrap;
		gap: 0.25rem 0.5rem;
	}
	.description {
		flex: 1 1 auto;
	}
</style>
