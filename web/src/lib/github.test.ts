import { afterEach, describe, expect, it } from 'vitest';
import type { GithubApp } from './api/types.ts';
import { installationOptions, parseGithubNotice, submitManifest } from './github.ts';
import { i18n } from './i18n/i18n.svelte.ts';

afterEach(() => {
	i18n.locale = 'en';
});

const notice = (query: string) => parseGithubNotice(new URLSearchParams(query));

describe('parseGithubNotice', () => {
	it('ignores pages without a GitHub outcome', () => {
		expect(notice('')).toBeNull();
		expect(notice('github=whatever')).toBeNull();
	});

	it('reports success', () => {
		expect(notice('github=connected')).toEqual({
			tone: 'success',
			message: 'GitHub connected. Now install the App on an account.'
		});
		expect(notice('github=installed')?.tone).toBe('success');
	});

	it('explains each failure reason', () => {
		const cases: Record<string, string> = {
			'invalid-state': 'expired',
			'github-refused': 'GitHub refused',
			'already-connected': 'already connected',
			'missing-code': 'did not send a code',
			'missing-installation': 'did not send the installation',
			error: 'server log'
		};
		for (const [reason, text] of Object.entries(cases)) {
			const result = notice(`github=error&reason=${reason}`);
			expect(result?.tone, reason).toBe('danger');
			expect(result?.message, reason).toContain('Connecting GitHub failed.');
			expect(result?.message, reason).toContain(text);
		}
	});

	it('warns when an installation could not be verified', () => {
		const result = notice('github=unverified&reason=github-refused');
		expect(result?.tone).toBe('warning');
		expect(result?.message).toContain('could not be verified');
		expect(result?.message).toContain('GitHub refused');
	});

	it('speaks Spanish', () => {
		i18n.locale = 'es';
		expect(notice('github=connected')?.message).toBe('GitHub conectado. Ahora hay que instalar la App en una cuenta.');
		expect(notice('github=error&reason=missing-code')?.message).toContain('GitHub no devolvió ningún código');
	});
});

const app = (id: string, installations: GithubApp['installations']): GithubApp => ({
	id,
	app_id: 1,
	slug: 'zefir',
	name: 'Zefir',
	owner: 'acme',
	html_url: 'https://github.com/apps/zefir',
	created_at: 0,
	installations
});

describe('installationOptions', () => {
	it('lists every installation of every App by account, marking suspended ones', () => {
		const options = installationOptions([
			app('a1', [
				{ id: 2, account: 'zoe', account_type: 'User', repository_selection: 'all', suspended: false, updated_at: 0 }
			]),
			app('a2', [
				{ id: 3, account: 'acme', account_type: 'Organization', repository_selection: 'selected', suspended: true, updated_at: 0 }
			])
		]);
		expect(options).toEqual([
			{ id: 3, appId: 'a2', label: 'acme (suspended)', suspended: true },
			{ id: 2, appId: 'a1', label: 'zoe', suspended: false }
		]);
	});
});

describe('submitManifest', () => {
	it('posts the manifest as one JSON form field to GitHub', () => {
		const created: Record<string, unknown>[] = [];
		let submitted = false;
		const element = (tag: string) => {
			const el: Record<string, unknown> = {
				tag,
				style: {},
				children: [] as unknown[],
				appendChild(child: unknown) {
					(el.children as unknown[]).push(child);
				},
				submit() {
					submitted = true;
				}
			};
			created.push(el);
			return el;
		};
		const body = { appendChild: () => {} };
		const doc = { createElement: element, body } as unknown as Document;
		submitManifest({ post_url: 'https://github.com/settings/apps/new?state=s', manifest: { name: 'Zefir' }, state: 's' }, doc);
		const [form, field] = created;
		expect(form).toMatchObject({ tag: 'form', method: 'post', action: 'https://github.com/settings/apps/new?state=s' });
		expect(field).toMatchObject({ tag: 'input', type: 'hidden', name: 'manifest', value: '{"name":"Zefir"}' });
		expect(submitted).toBe(true);
	});
});
