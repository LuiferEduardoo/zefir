// What the service form's GitHub source fields pick from: the installations
// of the connected Apps, then the repositories of one installation, then the
// branches of one repository, each loaded when the previous one is chosen.

import { errorMessage } from './api/client.ts';
import type { GithubOverview, GithubRepository } from './api/types.ts';
import { installationOptions, type InstallationOption } from './github.ts';
import type { SourceDraft } from './service-form.ts';

/** The API calls the picker needs (`api.github`). */
export interface GithubPickerApi {
	overview: () => Promise<GithubOverview>;
	repositories: (installation: number) => Promise<GithubRepository[]>;
	branches: (installation: number, repository: string) => Promise<string[]>;
}

/** The options the service form shows and the loads it asks for. */
export interface GithubFormOptions {
	readonly installations: readonly InstallationOption[];
	readonly repositories: readonly GithubRepository[];
	readonly branches: readonly string[];
	readonly loadingRepositories: boolean;
	readonly loadingBranches: boolean;
	readonly error: string | null;
	/** An installation was picked: load its repositories. */
	onInstallation: (installation: number) => void;
	/** A repository was picked: load its branches. */
	onRepository: (installation: number, repository: string) => void;
}

export class GithubPicker implements GithubFormOptions {
	/** `null` while unknown; `true` when the server is enabled and can build. */
	available = $state<boolean | null>(null);
	installations = $state.raw<InstallationOption[]>([]);
	repositories = $state.raw<GithubRepository[]>([]);
	branches = $state.raw<string[]>([]);
	loadingRepositories = $state(false);
	loadingBranches = $state(false);
	error = $state<string | null>(null);

	#api: GithubPickerApi;
	/** The latest requests: answers to older ones are dropped. */
	#repositoriesFor: number | null = null;
	#branchesFor = '';

	constructor(api: GithubPickerApi) {
		this.#api = api;
	}

	/**
	 * Asks the server whether GitHub sources are available and lists the
	 * installations. Any failure (403 for a non-admin, 503 when disabled)
	 * leaves GitHub unavailable.
	 */
	async load(): Promise<boolean> {
		try {
			const overview = await this.#api.overview();
			this.installations = installationOptions(overview.apps);
			this.available = overview.enabled && overview.builds;
		} catch {
			this.installations = [];
			this.available = false;
		}
		return this.available;
	}

	/** Loads what an existing source shows: its installation's repositories and its branches. */
	prefill(source: SourceDraft): void {
		if (source.kind !== 'github' || source.installationId === null) return;
		this.onInstallation(source.installationId);
		if (source.repository) this.onRepository(source.installationId, source.repository);
	}

	onInstallation = (installation: number): void => {
		this.#repositoriesFor = installation;
		this.repositories = [];
		this.branches = [];
		this.loadingRepositories = true;
		this.error = null;
		this.#api
			.repositories(installation)
			.then((list) => {
				if (this.#repositoriesFor === installation) this.repositories = list;
			})
			.catch((e: unknown) => {
				if (this.#repositoriesFor === installation) this.error = errorMessage(e);
			})
			.finally(() => {
				if (this.#repositoriesFor === installation) this.loadingRepositories = false;
			});
	};

	onRepository = (installation: number, repository: string): void => {
		const key = `${installation}:${repository}`;
		this.#branchesFor = key;
		this.branches = [];
		this.loadingBranches = true;
		this.error = null;
		this.#api
			.branches(installation, repository)
			.then((list) => {
				if (this.#branchesFor === key) this.branches = list;
			})
			.catch((e: unknown) => {
				if (this.#branchesFor === key) this.error = errorMessage(e);
			})
			.finally(() => {
				if (this.#branchesFor === key) this.loadingBranches = false;
			});
	};
}
