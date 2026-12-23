<script lang="ts">
	import { t } from '../../i18n/i18n.svelte.ts';
	import Button from '../atoms/Button.svelte';

	interface Props {
		/** Opens the image form of this project. */
		onFromImage: () => void;
		/** Opens the form with a GitHub source; absent when GitHub sources are unavailable. */
		onFromGithub?: () => void;
		onCancel: () => void;
	}

	let { onFromImage, onFromGithub, onCancel }: Props = $props();
</script>

<div class="stack chooser">
	<p class="small"><strong>{t('catalog.chooserTitle')}</strong></p>
	<div class="paths">
		<button type="button" class="path" onclick={onFromImage}>
			<strong>{t('catalog.fromImage')}</strong>
			<span class="small muted">{t('catalog.fromImageHint')}</span>
		</button>
		{#if onFromGithub}
			<button type="button" class="path" onclick={onFromGithub}>
				<strong>{t('git.fromGithub')}</strong>
				<span class="small muted">{t('git.fromGithubHint')}</span>
			</button>
		{/if}
		<a class="path" href="/catalog?category=database">
			<strong>{t('catalog.database')}</strong>
			<span class="small muted">{t('catalog.databaseHint')}</span>
		</a>
		<a class="path" href="/catalog">
			<strong>{t('catalog.catalog')}</strong>
			<span class="small muted">{t('catalog.catalogHint')}</span>
		</a>
	</div>
	<p class="small muted">{t('catalog.newProjectNote')}</p>
	<div><Button variant="ghost" onclick={onCancel}>{t('common.cancel')}</Button></div>
</div>

<style>
	.chooser {
		gap: 0.75rem;
	}
	.paths {
		display: grid;
		gap: 0.75rem;
		grid-template-columns: repeat(auto-fit, minmax(min(100%, 200px), 1fr));
	}
	.path {
		display: flex;
		flex-direction: column;
		gap: 0.25rem;
		text-align: left;
		font: inherit;
		color: var(--text);
		background: var(--surface-2);
		border: 1px solid var(--border);
		border-radius: var(--radius);
		padding: 0.75rem;
		cursor: pointer;
	}
	.path:hover {
		border-color: var(--accent);
		text-decoration: none;
	}
</style>
