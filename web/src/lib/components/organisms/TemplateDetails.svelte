<script lang="ts">
	import type { Template } from '../../api/types.ts';
	import { categoryLabel, localized } from '../../catalog.ts';
	import { i18n, t } from '../../i18n/i18n.svelte.ts';
	import Badge from '../atoms/Badge.svelte';
	import TemplateLogo from '../atoms/TemplateLogo.svelte';
	import Notice from '../molecules/Notice.svelte';

	interface Props {
		template: Template;
	}

	let { template }: Props = $props();
</script>

<div class="stack">
	<div class="row">
		{#if template.logo_url}<TemplateLogo src={template.logo_url} size={48} />{/if}
		<Badge tone="accent">{categoryLabel(template.category)}</Badge>
		{#each template.tags as tag (tag)}<Badge>{tag}</Badge>{/each}
	</div>
	<p>{localized(template.description, i18n.locale)}</p>
	{#if template.notes}
		<Notice tone="info" title={t('catalog.notes')}>{localized(template.notes, i18n.locale)}</Notice>
	{/if}
	<p class="row small">
		<a href={template.website} target="_blank" rel="noopener noreferrer">{t('catalog.website')}</a>
		<span aria-hidden="true">·</span>
		<a href={template.docs} target="_blank" rel="noopener noreferrer">{t('catalog.docs')}</a>
	</p>

	<h3>{t('catalog.services')}</h3>
	<div class="table-wrap">
		<table>
			<thead>
				<tr>
					<th>{t('catalog.colService')}</th>
					<th>{t('catalog.colImage')}</th>
					<th>{t('catalog.colPort')}</th>
					<th>{t('catalog.colExposure')}</th>
					<th>{t('catalog.colDependsOn')}</th>
				</tr>
			</thead>
			<tbody>
				{#each template.services as service (service.name)}
					<tr>
						<td class="mono">{service.name}</td>
						<td class="mono small break">{service.image}</td>
						<td>{service.port ?? '—'}</td>
						<td>
							<Badge tone={service.public ? 'info' : 'neutral'}>
								{service.public ? t('catalog.public') : t('catalog.internal')}
							</Badge>
						</td>
						<td class="mono small">{service.depends_on.join(', ') || '—'}</td>
					</tr>
				{/each}
			</tbody>
		</table>
	</div>

	{#if template.secrets.length}
		<p class="small">
			<strong>{t('catalog.generatedSecrets')}:</strong>
			<span class="mono break">{template.secrets.join(', ')}</span>
			<span class="muted">— {t('catalog.generatedSecretsHint')}</span>
		</p>
	{/if}
</div>
