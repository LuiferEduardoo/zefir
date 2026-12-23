// Service catalog: localized template texts, the grid's search and category
// filter, and the progress of an instantiation's deployments.

import type { Deployment, DeploymentStatus, LocalizedText, Template, TemplateCategory } from './api/types.ts';
import type { Tone } from './components/atoms/tone.ts';
import type { Locale } from './i18n/types.ts';
import { tv } from './i18n/i18n.svelte.ts';

/** Every category, in the order the filter lists them. */
export const CATEGORIES: readonly TemplateCategory[] = [
	'database',
	'automation',
	'cms',
	'analytics',
	'monitoring',
	'storage',
	'devtools',
	'security',
	'communication',
	'productivity',
	'ai',
	'search',
	'messaging',
	'admin'
];

/** The text in `locale`, falling back to English when it is missing or empty. */
export function localized(text: LocalizedText, locale: Locale): string {
	const value = text[locale];
	return value && value.trim() ? value : text.en;
}

/** A category's label in the current language (unknown ones as they are). */
export const categoryLabel = (category: string): string => tv('catalog.category', category);

export interface CatalogFilter {
	/** Free text matched against the name, the description (any language), the tags and the id. */
	query: string;
	/** A category, or `''` for every category. */
	category: string;
}

/** Lowercase without accents, so "categoria" finds "categoría". */
const fold = (text: string): string =>
	text
		.normalize('NFD')
		.replace(/[̀-ͯ]/g, '')
		.toLowerCase();

/**
 * The templates matching `filter`, in their order. Every word of the query
 * must appear in the template's name, id, tags or description (in any language).
 */
export function filterTemplates(templates: readonly Template[], filter: CatalogFilter): Template[] {
	const words = fold(filter.query).split(/\s+/).filter(Boolean);
	return templates.filter((template) => {
		if (filter.category && template.category !== filter.category) return false;
		if (words.length === 0) return true;
		const haystack = fold(
			[template.name, template.id, ...template.tags, template.description.en, template.description.es].join(' ')
		);
		return words.every((word) => haystack.includes(word));
	});
}

/** The categories present in `templates`, in `CATEGORIES` order (unknown ones last, sorted). */
export function categoriesOf(templates: readonly Template[]): string[] {
	const present = new Set(templates.map((t) => t.category));
	const known = CATEGORIES.filter((c) => present.has(c));
	const unknown = [...present].filter((c) => !(CATEGORIES as readonly string[]).includes(c)).sort();
	return [...known, ...unknown];
}

/** Where a service of an instantiation stands. */
export type ProgressState = 'waiting' | 'in_progress' | 'succeeded' | 'failed' | 'not_deployed';

export interface ServiceProgress {
	service: string;
	/** Its level in `deploy_order` (0 first). */
	level: number;
	state: ProgressState;
	/** The latest deployment's status, when it has one. */
	status: DeploymentStatus | null;
	/** The latest deployment, when it has one. */
	deployment: Deployment | null;
}

/**
 * Each service's progress from its latest deployment (`undefined`: not
 * fetched yet, `null`: none). Once a deployment failed, services without a
 * deployment will never get one from the chain: they are `not_deployed`.
 */
export function instantiationProgress(
	deployOrder: readonly (readonly string[])[],
	latest: Readonly<Record<string, Deployment | null | undefined>>
): ServiceProgress[] {
	const rows: ServiceProgress[] = deployOrder.flatMap((level, i) =>
		level.map((service) => {
			const deployment = latest[service] ?? null;
			const state: ProgressState = !deployment
				? 'waiting'
				: deployment.status === 'succeeded'
					? 'succeeded'
					: deployment.status === 'failed'
						? 'failed'
						: 'in_progress';
			return { service, level: i, state, status: deployment?.status ?? null, deployment };
		})
	);
	if (rows.some((r) => r.state === 'failed'))
		for (const row of rows) if (row.state === 'waiting') row.state = 'not_deployed';
	return rows;
}

/**
 * Whether the progress will not change any more: every service succeeded, or
 * one failed and none is still deploying.
 */
export function progressFinished(rows: readonly ServiceProgress[]): boolean {
	if (rows.length === 0) return true;
	if (rows.every((r) => r.state === 'succeeded')) return true;
	return rows.some((r) => r.state === 'failed') && !rows.some((r) => r.state === 'in_progress');
}

/** The tone of a progress badge. */
export function progressTone(state: ProgressState): Tone {
	if (state === 'succeeded') return 'success';
	if (state === 'failed') return 'danger';
	if (state === 'in_progress') return 'info';
	if (state === 'not_deployed') return 'warning';
	return 'neutral';
}
