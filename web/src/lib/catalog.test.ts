import { afterEach, describe, expect, it } from 'vitest';
import type { Deployment, Template } from './api/types.ts';
import {
	categoriesOf,
	categoryLabel,
	filterTemplates,
	instantiationProgress,
	localized,
	progressFinished,
	progressTone
} from './catalog.ts';
import { i18n } from './i18n/i18n.svelte.ts';

afterEach(() => {
	i18n.locale = 'en';
});

const template = (id: string, name: string, category: string, extra: Partial<Template> = {}): Template => ({
	id,
	name,
	category,
	description: { en: `${name} in English`, es: `${name} en español` },
	notes: null,
	website: 'https://example.com',
	docs: 'https://example.com/docs',
	tags: [],
	needs_domain: false,
	inputs: [],
	secrets: [],
	services: [],
	...extra
});

const templates = [
	template('n8n', 'n8n', 'automation', { tags: ['workflows'], needs_domain: true }),
	template('postgresql', 'PostgreSQL', 'database', {
		tags: ['sql'],
		description: { en: 'Relational database.', es: 'Base de datos relacional.' }
	}),
	template('redis', 'Redis', 'database', { tags: ['cache', 'key-value'] }),
	template('wordpress', 'WordPress', 'cms', { tags: ['blog', 'php'] })
];

describe('localized', () => {
	it('picks the language and falls back to English', () => {
		expect(localized({ en: 'Hello', es: 'Hola' }, 'es')).toBe('Hola');
		expect(localized({ en: 'Hello', es: 'Hola' }, 'en')).toBe('Hello');
		expect(localized({ en: 'Hello', es: '  ' }, 'es')).toBe('Hello');
	});
});

describe('filterTemplates', () => {
	it('keeps everything without a query or category', () => {
		expect(filterTemplates(templates, { query: '', category: '' })).toHaveLength(4);
	});

	it('filters by category', () => {
		expect(filterTemplates(templates, { query: '', category: 'database' }).map((t) => t.id)).toEqual([
			'postgresql',
			'redis'
		]);
	});

	it('matches name, tags and descriptions in any language, ignoring case and accents', () => {
		const ids = (query: string) => filterTemplates(templates, { query, category: '' }).map((t) => t.id);
		expect(ids('WORD')).toEqual(['wordpress']);
		expect(ids('cache')).toEqual(['redis']);
		expect(ids('relational')).toEqual(['postgresql']);
		expect(ids('relacional')).toEqual(['postgresql']);
		expect(ids('espanol')).toEqual(['n8n', 'redis', 'wordpress']);
		expect(ids('blog php')).toEqual(['wordpress']);
		expect(ids('blog sql')).toEqual([]);
	});

	it('combines the query and the category', () => {
		expect(filterTemplates(templates, { query: 'sql', category: 'cms' })).toEqual([]);
		expect(filterTemplates(templates, { query: 'sql', category: 'database' }).map((t) => t.id)).toEqual([
			'postgresql'
		]);
	});
});

describe('categoriesOf', () => {
	it('lists present categories in catalog order, unknown ones last', () => {
		expect(categoriesOf([...templates, template('x', 'X', 'zzz')])).toEqual(['database', 'automation', 'cms', 'zzz']);
	});
});

describe('categoryLabel', () => {
	it('translates known categories and keeps unknown ones', () => {
		expect(categoryLabel('devtools')).toBe('Developer tools');
		i18n.locale = 'es';
		expect(categoryLabel('database')).toBe('Base de datos');
		expect(categoryLabel('zzz')).toBe('zzz');
	});
});

const deployment = (status: Deployment['status']): Deployment => ({
	id: `d-${status}`,
	service_id: 's',
	release_id: 'r',
	status,
	trigger: 'manual',
	started_at: 0,
	finished_at: null,
	error: status === 'failed' ? 'probe timed out' : null
});

describe('instantiationProgress', () => {
	const order = [['db'], ['cache'], ['web']];

	it('waits for services without a deployment', () => {
		const rows = instantiationProgress(order, {});
		expect(rows.map((r) => [r.service, r.level, r.state])).toEqual([
			['db', 0, 'waiting'],
			['cache', 1, 'waiting'],
			['web', 2, 'waiting']
		]);
		expect(progressFinished(rows)).toBe(false);
	});

	it('follows the latest deployment of each service', () => {
		const rows = instantiationProgress(order, { db: deployment('succeeded'), cache: deployment('probing'), web: null });
		expect(rows.map((r) => r.state)).toEqual(['succeeded', 'in_progress', 'waiting']);
		expect(rows[1].status).toBe('probing');
		expect(progressFinished(rows)).toBe(false);
	});

	it('is finished when every service succeeded', () => {
		const rows = instantiationProgress(order, {
			db: deployment('succeeded'),
			cache: deployment('succeeded'),
			web: deployment('succeeded')
		});
		expect(progressFinished(rows)).toBe(true);
	});

	it('marks the rest as not deployed once one failed', () => {
		const rows = instantiationProgress(order, { db: deployment('failed') });
		expect(rows.map((r) => r.state)).toEqual(['failed', 'not_deployed', 'not_deployed']);
		expect(progressFinished(rows)).toBe(true);
	});

	it('keeps following a sibling still deploying after a failure', () => {
		const rows = instantiationProgress([['db', 'cache'], ['web']], {
			db: deployment('failed'),
			cache: deployment('pulling')
		});
		expect(rows.map((r) => r.state)).toEqual(['failed', 'in_progress', 'not_deployed']);
		expect(progressFinished(rows)).toBe(false);
	});

	it('gives every state a tone', () => {
		expect(progressTone('succeeded')).toBe('success');
		expect(progressTone('failed')).toBe('danger');
		expect(progressTone('in_progress')).toBe('info');
		expect(progressTone('not_deployed')).toBe('warning');
		expect(progressTone('waiting')).toBe('neutral');
	});
});
