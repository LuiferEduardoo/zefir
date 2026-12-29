import source from '../../../crates/zefir-domain/src/compose/finding.rs?raw';
import { afterEach, describe, expect, it } from 'vitest';
import type { ComposeFinding, ComposePreview, ComposeService } from './api/types.ts';
import {
	addServices,
	codeParts,
	composeBody,
	emptyComposeFields,
	emptyServiceFields,
	findingText,
	isPreviewed,
	sortFindings,
	toggled,
	unknownChoices,
	withoutChoices,
	type ComposeFields
} from './compose.ts';
import { i18n } from './i18n/i18n.svelte.ts';
import { en } from './i18n/catalog.ts';

const fields = (over: Partial<ComposeFields> = {}): ComposeFields => ({
	...emptyComposeFields(),
	project: 'shop',
	file: 'services: {}',
	...over
});

const finding = (over: Partial<ComposeFinding>): ComposeFinding => ({
	level: 'warning',
	code: 'no-domain',
	service: null,
	line: null,
	params: {},
	message: '',
	...over
});

const preview = (over: Partial<ComposePreview>): ComposePreview => ({
	project: 'shop',
	suggested_name: null,
	blocked: false,
	digest: 'd',
	conflicts: [],
	findings: [],
	hidden_findings: 0,
	services: [],
	skipped: [],
	profiles: [],
	deploy_order: [],
	internal_network: false,
	env_files: [],
	empty_volumes: {},
	host_paths: {},
	...over
});

afterEach(() => {
	i18n.locale = 'en';
});

describe('finding texts', () => {
	// `Code` and `Reason` in the domain declare each code with its English text.
	const declared = (macro: string): Record<string, string> => {
		const block = source.split(`\n${macro}! {\n`)[1].split('\n}\n')[0];
		const lines = [...block.matchAll(/^ {4}\w+ "([a-z-]+)" "((?:[^"\\]|\\.)*)",$/gm)];
		expect(lines).toHaveLength(block.trim().split('\n').length);
		return Object.fromEntries(lines.map(([, code, text]) => [code, text.replaceAll('\\"', '"')]));
	};
	const messages = (prefix: string): Record<string, string> =>
		Object.fromEntries(
			Object.entries(en)
				.filter(([key]) => key.startsWith(prefix))
				.map(([key, text]) => [key.slice(prefix.length), text])
		);

	it('cover every code and reason of the server with its text', () => {
		expect(messages('compose.finding.')).toEqual(declared('codes'));
		expect(messages('compose.reason.')).toEqual(declared('reasons'));
	});

	it('are translated with their parameters and reason', () => {
		const refused = finding({ code: 'refused-key', params: { key: 'user', reason: 'process' } });
		expect(findingText(refused)).toBe(
			'`user` is not supported: the program would run differently, perhaps as another user'
		);
		i18n.locale = 'es';
		expect(findingText(refused)).toBe(
			'`user` no se admite: el programa se ejecutaría de otra manera, quizá como otro usuario'
		);
	});

	it('fall back to the English message of a newer server', () => {
		expect(findingText(finding({ code: 'from-the-future', message: 'something new' }))).toBe('something new');
	});

	it('do not expand a parameter again', () => {
		expect(findingText(finding({ code: 'env-file-missing', params: { path: '{path}' } }))).toBe(
			'add the contents of `{path}`'
		);
	});

	it('split into text and code', () => {
		expect(codeParts('add `x` now')).toEqual([
			{ text: 'add ', code: false },
			{ text: 'x', code: true },
			{ text: ' now', code: false }
		]);
	});
});

describe('the request', () => {
	it('has only what was decided', () => {
		const { body, errors } = composeBody(fields({ services: { web: emptyServiceFields() } }));
		expect(errors).toEqual({});
		expect(body).toEqual({ project: 'shop', file: 'services: {}' });
	});

	it('carries every decision', () => {
		const { body } = composeBody(
			fields({
				project: ' shop ',
				displayName: ' My shop ',
				node: 'edge-1',
				env: 'A=1',
				envFiles: { './web.env': 'B=2', './unused.env': '' },
				profiles: ['dev'],
				services: {
					web: { domains: 'a.example, b.example/x', port: '3000', probePort: '0', secrets: { KEY: false } }
				},
				emptyVolumes: ['./media'],
				hostPaths: ['/srv/b', '/srv/a']
			})
		);
		expect(body).toEqual({
			project: 'shop',
			display_name: 'My shop',
			node: 'edge-1',
			file: 'services: {}',
			env: 'A=1',
			env_files: { './web.env': 'B=2' },
			profiles: ['dev'],
			services: {
				web: { domains: ['a.example', 'b.example/x'], port: 3000, probe_port: 0, secrets: { KEY: false } }
			},
			empty_volumes: ['./media'],
			host_paths: ['/srv/a', '/srv/b']
		});
	});

	it('is not built from an invalid form', () => {
		const { body, errors } = composeBody(
			fields({
				project: 'Shop!',
				file: ' ',
				env: 'x'.repeat(64 * 1024 + 1),
				services: { web: { ...emptyServiceFields(), port: '0', probePort: '65536' } }
			})
		);
		expect(body).toBeNull();
		expect(errors.project).toBeTruthy();
		expect(errors.file).toBe('Paste or choose a Compose file.');
		expect(errors.env).toBe('Too large: at most 64 KiB.');
		expect(errors.ports?.web).toEqual({
			port: 'A number from 1 to 65535.',
			probePort: 'A number from 0 to 65535.'
		});
	});
});

describe('a preview', () => {
	it('is stale after any change, until it is taken back', () => {
		const state = fields({ env: 'A=1', services: { web: emptyServiceFields() } });
		const previewed = composeBody(state).body;
		expect(isPreviewed(state, previewed)).toBe(true);
		expect(isPreviewed(state, null)).toBe(false);
		for (const change of [
			{ file: 'services: {} ' },
			{ env: 'A=2' },
			{ project: 'other' },
			{ hostPaths: ['/srv'] },
			{ services: { web: { ...emptyServiceFields(), secrets: { A: true } } } },
			{ project: '' }
		])
			expect(isPreviewed({ ...state, ...change }, previewed), JSON.stringify(change)).toBe(false);
		expect(isPreviewed({ ...state, hostPaths: toggled(toggled([], '/srv', true), '/srv', false) }, previewed)).toBe(true);
	});

	it('names the choices the file has no use for, which can be forgotten', () => {
		const unknown = (name: string) => finding({ level: 'blocker', code: 'choice-unknown', params: { name } });
		const names = unknownChoices(
			preview({ findings: [unknown('old'), unknown('web/GONE'), unknown('/srv/x'), finding({})] })
		);
		expect(names).toEqual(['old', 'web/GONE', '/srv/x']);
		const kept = withoutChoices(
			fields({
				services: {
					old: { ...emptyServiceFields(), domains: 'x.example' },
					web: { ...emptyServiceFields(), secrets: { GONE: true, KEY: false } }
				},
				hostPaths: ['/srv/x', '/srv/y']
			}),
			names
		);
		expect(kept.services).toEqual({ web: { ...emptyServiceFields(), secrets: { KEY: false } } });
		expect(kept.hostPaths).toEqual(['/srv/y']);
	});

	it('shows blockers first and the rest by service', () => {
		const web = { name: 'web' } as ComposeService;
		const blocker = finding({ level: 'blocker', service: 'web' });
		const ofWeb = finding({ service: 'web' });
		const skipped = finding({ level: 'note', service: 'debug' });
		const sorted = sortFindings(preview({ services: [web], findings: [blocker, ofWeb, skipped] }));
		expect(sorted).toEqual({ blockers: [blocker], file: [skipped], services: { web: [ofWeb] } });
	});

	it('gives new services a place in the form without losing others', () => {
		const state = fields({ services: { web: { ...emptyServiceFields(), port: '80' } } });
		addServices(state, preview({ services: [{ name: 'web' }, { name: 'db' }] as ComposeService[] }));
		expect(state.services.web.port).toBe('80');
		expect(state.services.db).toEqual(emptyServiceFields());
	});
});
