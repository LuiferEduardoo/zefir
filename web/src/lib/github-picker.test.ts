import { describe, expect, it } from 'vitest';
import { ApiError } from './api/client.ts';
import type { GithubOverview } from './api/types.ts';
import { GithubPicker } from './github-picker.svelte.ts';
import { emptySource } from './service-form.ts';

const overview = (enabled = true, builds = true): GithubOverview => ({
	enabled,
	builds,
	public_url: 'https://zefir.example.com',
	webhook_url: 'https://zefir.example.com/api/v1/hooks/github',
	apps: [
		{
			id: 'a1',
			app_id: 1,
			slug: 'zefir',
			name: 'Zefir',
			owner: 'acme',
			html_url: '',
			created_at: 0,
			installations: [{ id: 42, account: 'acme', account_type: 'Organization', repository_selection: 'all', suspended: false, updated_at: 0 }]
		}
	]
});

const flush = () => new Promise((resolve) => setTimeout(resolve, 0));

function fakeApi(o: () => Promise<GithubOverview>) {
	const calls: string[] = [];
	return {
		calls,
		api: {
			overview: o,
			repositories: async (installation: number) => {
				calls.push(`repos:${installation}`);
				return [{ id: 7, full_name: 'acme/web', default_branch: 'main', private: false }];
			},
			branches: async (installation: number, repository: string) => {
				calls.push(`branches:${installation}:${repository}`);
				return ['main', 'dev'];
			}
		}
	};
}

describe('GithubPicker', () => {
	it('is available only when the server is enabled and can build', async () => {
		expect(await new GithubPicker(fakeApi(async () => overview()).api).load()).toBe(true);
		expect(await new GithubPicker(fakeApi(async () => overview(true, false)).api).load()).toBe(false);
		expect(await new GithubPicker(fakeApi(async () => overview(false)).api).load()).toBe(false);
	});

	it('hides GitHub when the request fails (not an admin, disabled)', async () => {
		const picker = new GithubPicker(fakeApi(() => Promise.reject(new ApiError(403, 'forbidden'))).api);
		expect(await picker.load()).toBe(false);
		expect(picker.available).toBe(false);
		expect(picker.installations).toEqual([]);
	});

	it('loads the repositories, then the branches, of an existing source', async () => {
		const { api, calls } = fakeApi(async () => overview());
		const picker = new GithubPicker(api);
		await picker.load();
		expect(picker.installations.map((i) => i.label)).toEqual(['acme']);
		const source = { ...emptySource('github'), installationId: 42, appId: 'a1', repository: 'acme/web', repositoryId: 7, branch: 'dev' };
		picker.prefill(source);
		await flush();
		expect(calls).toEqual(['repos:42', 'branches:42:acme/web']);
		expect(picker.repositories.map((r) => r.full_name)).toEqual(['acme/web']);
		expect(picker.branches).toEqual(['main', 'dev']);
		expect(picker.loadingRepositories).toBe(false);
		expect(picker.loadingBranches).toBe(false);
	});

	it('shows a failed load', async () => {
		const { api } = fakeApi(async () => overview());
		const picker = new GithubPicker({ ...api, repositories: () => Promise.reject(new ApiError(502, 'GitHub is down')) });
		picker.onInstallation(42);
		expect(picker.loadingRepositories).toBe(true);
		await flush();
		expect(picker.error).toBe('GitHub is down');
		expect(picker.loadingRepositories).toBe(false);
	});
});
