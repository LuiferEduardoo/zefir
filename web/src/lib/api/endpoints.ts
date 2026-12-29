// One function per API endpoint (docs/api.md). Paths are relative to /api/v1.

import { type ApiClient, seg } from './client.ts';
import type {
	Alert,
	AlertChannel,
	AlertChannelCreate,
	AlertChannelPatch,
	ApiToken,
	AuditEntry,
	AuthStatus,
	Backup,
	BackupDestination,
	BackupDestinationBody,
	BackupPolicy,
	BackupPolicyBody,
	BackupSuggestion,
	Build,
	CreatedApiToken,
	CreatedEnrollToken,
	Deployment,
	DeploymentAccepted,
	DeploymentEvent,
	DeploymentTargets,
	ComposeBody,
	ComposeImported,
	ComposePreview,
	Instantiation,
	InstantiateBody,
	EnrollToken,
	EnrollTokenBody,
	GithubApp,
	GithubManifest,
	GithubOverview,
	GithubRepository,
	MaskedSecret,
	MetricSeries,
	NodeDetail,
	NodeInfo,
	Principal,
	Project,
	RegistryCredential,
	RegistryCredentialBody,
	Release,
	RestoreBody,
	Rollout,
	Scope,
	Service,
	ServiceBody,
	ServiceHealth,
	SessionInfo,
	SheddingPolicy,
	SheddingPolicyResponse,
	SheddingStatus,
	Template,
	UpdateSettings,
	UpdateStatus,
	User
} from './types.ts';

export interface MetricsQuery {
	from?: number;
	to?: number;
	resolution?: 'raw' | '1m';
}

export const servicePath = (project: string, service: string): string =>
	`/projects/${seg(project)}/services/${seg(service)}`;

export function makeApi(client: ApiClient) {
	const get = <T>(path: string, query?: Record<string, string | number | boolean | undefined>) =>
		client.request<T>('GET', path, { query });
	const post = <T>(path: string, body?: unknown) => client.request<T>('POST', path, { body });
	const put = <T>(path: string, body?: unknown) => client.request<T>('PUT', path, { body });
	const patch = <T>(path: string, body?: unknown) => client.request<T>('PATCH', path, { body });
	const del = <T = void>(path: string) => client.request<T>('DELETE', path);

	return {
		auth: {
			status: () => client.request<AuthStatus>('GET', '/auth/status', { skipUnauthorized: true }),
			setup: (body: { setup_token: string; username: string; password: string }) =>
				client.request<Principal>('POST', '/auth/setup', { body, skipUnauthorized: true }),
			login: (body: { username: string; password: string }) =>
				client.request<Principal>('POST', '/auth/login', { body, skipUnauthorized: true }),
			logout: () => client.request<void>('POST', '/auth/logout', { skipUnauthorized: true }),
			/** The current principal; never triggers the global 401 handler. */
			session: () => client.request<Principal>('GET', '/auth/session', { skipUnauthorized: true }),
			sessions: () => get<SessionInfo[]>('/auth/sessions'),
			revokeSession: (id: string) => del(`/auth/sessions/${seg(id)}`)
		},
		users: {
			list: () => get<User[]>('/users'),
			create: (body: { username: string; password: string; role: Scope }) => post<User>('/users', body),
			setRole: (id: string, role: Scope) => patch<User>(`/users/${seg(id)}`, { role }),
			remove: (id: string) => del(`/users/${seg(id)}`),
			changePassword: (body: { current_password: string; new_password: string }) =>
				put<void>('/users/me/password', body)
		},
		tokens: {
			list: () => get<ApiToken[]>('/tokens'),
			create: (body: { name: string; scopes: Scope[]; ttl_days?: number }) =>
				post<CreatedApiToken>('/tokens', body),
			revoke: (id: string) => del(`/tokens/${seg(id)}`)
		},
		audit: {
			list: (query: { limit?: number; before?: number } = {}) => get<AuditEntry[]>('/audit', query)
		},
		projects: {
			list: () => get<Project[]>('/projects'),
			get: (project: string) => get<Project>(`/projects/${seg(project)}`),
			create: (body: { name: string; display_name?: string | null; internal_network: boolean }) =>
				post<Project>('/projects', body),
			/** Sets (or, with `null`, removes) the display name; the slug never changes. */
			rename: (project: string, displayName: string | null) =>
				patch<Project>(`/projects/${seg(project)}`, { display_name: displayName }),
			remove: (project: string) => del(`/projects/${seg(project)}`)
		},
		services: {
			list: (project: string) => get<Service[]>(`/projects/${seg(project)}/services`),
			get: (project: string, service: string) => get<Service>(servicePath(project, service)),
			create: (project: string, body: ServiceBody) =>
				post<Service>(`/projects/${seg(project)}/services`, body),
			update: (project: string, service: string, body: ServiceBody) =>
				put<Service>(servicePath(project, service), body),
			remove: (project: string, service: string) => del(servicePath(project, service)),
			start: (project: string, service: string) => post<void>(`${servicePath(project, service)}/start`),
			stop: (project: string, service: string) => post<void>(`${servicePath(project, service)}/stop`),
			restart: (project: string, service: string) =>
				post<void>(`${servicePath(project, service)}/restart`),
			rotateWebhookSecret: (project: string, service: string) =>
				post<{ secret: string }>(`${servicePath(project, service)}/webhook-secret`),
			health: (project: string, service: string) =>
				get<ServiceHealth>(`${servicePath(project, service)}/health`),
			metrics: (project: string, service: string, query: MetricsQuery = {}) =>
				get<MetricSeries>(`${servicePath(project, service)}/metrics`, { ...query })
		},
		secrets: {
			listProject: (project: string) => get<MaskedSecret[]>(`/projects/${seg(project)}/secrets`),
			setProject: (project: string, key: string, value: string) =>
				put<MaskedSecret>(`/projects/${seg(project)}/secrets/${seg(key)}`, { value }),
			removeProject: (project: string, key: string) =>
				del(`/projects/${seg(project)}/secrets/${seg(key)}`),
			listService: (project: string, service: string) =>
				get<MaskedSecret[]>(`${servicePath(project, service)}/secrets`),
			setService: (project: string, service: string, key: string, value: string) =>
				put<MaskedSecret>(`${servicePath(project, service)}/secrets/${seg(key)}`, { value }),
			removeService: (project: string, service: string, key: string) =>
				del(`${servicePath(project, service)}/secrets/${seg(key)}`)
		},
		deployments: {
			create: (project: string, service: string, image: string, targets?: DeploymentTargets) =>
				post<DeploymentAccepted>(`${servicePath(project, service)}/deployments`, targets ? { image, targets } : { image }),
			listForService: (project: string, service: string, limit = 20) =>
				get<Deployment[]>(`${servicePath(project, service)}/deployments`, { limit }),
			list: (limit = 20) => get<Deployment[]>('/deployments', { limit }),
			get: (id: string) => get<Deployment>(`/deployments/${seg(id)}`),
			events: (id: string) => get<DeploymentEvent[]>(`/deployments/${seg(id)}/events`),
			releases: (project: string, service: string) =>
				get<Release[]>(`${servicePath(project, service)}/releases`),
			rollback: (project: string, service: string, releaseId?: string, targets?: DeploymentTargets) =>
				// Always a JSON body: the server rejects an empty body sent as JSON.
				post<DeploymentAccepted>(`${servicePath(project, service)}/rollback`, {
					...(releaseId ? { release_id: releaseId } : {}),
					...(targets ? { targets } : {})
				}),
			rollout: (id: string) => get<Rollout>(`/rollouts/${seg(id)}`)
		},
		monitoring: {
			hostMetrics: (query: MetricsQuery = {}) => get<MetricSeries>('/metrics/host', { ...query }),
			health: () => get<ServiceHealth[]>('/health'),
			alerts: (query: { limit?: number; before?: number; open?: boolean } = {}) =>
				get<Alert[]>('/alerts', { ...query, open: query.open ? true : undefined })
		},
		nodes: {
			list: () => get<NodeInfo[]>('/nodes'),
			get: (node: string) => get<NodeDetail>(`/nodes/${seg(node)}`),
			revoke: (node: string) => del<NodeInfo>(`/nodes/${seg(node)}`),
			setTags: (node: string, tags: string[]) => put<NodeInfo>(`/nodes/${seg(node)}/tags`, { tags }),
			metrics: (node: string, query: MetricsQuery = {}) =>
				get<MetricSeries>(`/nodes/${seg(node)}/metrics`, { ...query }),
			health: (node: string) => get<ServiceHealth[]>(`/nodes/${seg(node)}/health`),
			enrollTokens: () => get<EnrollToken[]>('/nodes/enroll-tokens'),
			createEnrollToken: (body: EnrollTokenBody) => post<CreatedEnrollToken>('/nodes/enroll-tokens', body),
			deleteEnrollToken: (id: string) => del(`/nodes/enroll-tokens/${seg(id)}`)
		},
		channels: {
			list: () => get<AlertChannel[]>('/alert-channels'),
			get: (id: string) => get<AlertChannel>(`/alert-channels/${seg(id)}`),
			create: (body: AlertChannelCreate) => post<AlertChannel>('/alert-channels', body),
			update: (id: string, body: AlertChannelPatch) => patch<AlertChannel>(`/alert-channels/${seg(id)}`, body),
			remove: (id: string) => del(`/alert-channels/${seg(id)}`),
			test: (id: string) => post<void>(`/alert-channels/${seg(id)}/test`)
		},
		registries: {
			list: () => get<RegistryCredential[]>('/registries'),
			/** Creates or replaces the credential of `host`. */
			set: (host: string, body: RegistryCredentialBody) => put<RegistryCredential>(`/registries/${seg(host)}`, body),
			remove: (host: string) => del(`/registries/${seg(host)}`)
		},
		templates: {
			list: () => get<Template[]>('/templates'),
			get: (id: string) => get<Template>(`/templates/${seg(id)}`),
			/** Creates a new project from the template; the generated secrets appear only in this answer. */
			instantiate: (id: string, body: InstantiateBody) =>
				post<Instantiation>(`/templates/${seg(id)}/instantiate`, body)
		},
		compose: {
			/** What a Compose file would become. Nothing is stored. */
			preview: (body: ComposeBody) => post<ComposePreview>('/compose/preview', body),
			/** Creates the new project of a previewed file; needs the preview's digest. */
			import: (body: ComposeBody) => post<ComposeImported>('/compose/import', body)
		},
		update: {
			status: () => get<UpdateStatus>('/update'),
			check: () => post<UpdateStatus>('/update/check'),
			/** Asks this host's updater for the latest release (or updates lagging agents). */
			apply: () => post<UpdateStatus>('/update/apply'),
			setSettings: (settings: UpdateSettings) => put<UpdateSettings>('/update/settings', settings)
		},
		github: {
			/** Whether GitHub sources are available, the URLs and the connected Apps (admin). */
			overview: () => get<GithubOverview>('/github'),
			/** A manifest to submit to GitHub as a form (dashboard session only). */
			manifest: (organization?: string) =>
				post<GithubManifest>('/github/apps/manifest', organization ? { organization } : {}),
			/** The GitHub URL that installs the App. */
			install: (id: string) => post<{ url: string }>(`/github/apps/${seg(id)}/install`),
			sync: (id: string) => post<GithubApp>(`/github/apps/${seg(id)}/sync`),
			remove: (id: string) => del<{ removed: boolean; note: string }>(`/github/apps/${seg(id)}`),
			repositories: (installation: number) =>
				get<GithubRepository[]>(`/github/installations/${seg(String(installation))}/repositories`),
			branches: (installation: number, repository: string) =>
				get<string[]>(`/github/installations/${seg(String(installation))}/branches`, { repository })
		},
		builds: {
			/** Builds the source branch's head (or `commit`) and, by default, deploys it. */
			create: (project: string, service: string, body: { commit?: string; deploy?: boolean } = {}) =>
				post<Build>(`${servicePath(project, service)}/builds`, body),
			listForService: (project: string, service: string, limit = 20) =>
				get<Build[]>(`${servicePath(project, service)}/builds`, { limit }),
			list: (limit = 20) => get<Build[]>('/builds', { limit }),
			get: (id: string) => get<Build>(`/builds/${seg(id)}`)
		},
		backups: {
			list: (query: { project?: string; service?: string; limit?: number } = {}) => get<Backup[]>('/backups', query),
			restore: (id: string, body: RestoreBody) => post<Backup>(`/backups/${seg(id)}/restore`, body),
			/** Nothing once deleted; the backup when its file could not be deleted yet. */
			remove: (id: string) => del<Backup | undefined>(`/backups/${seg(id)}`),
			/** Removes the record only. */
			forget: (id: string) => del(`/backups/${seg(id)}?forget=true`),
			suggestion: (project: string, service: string) =>
				get<BackupSuggestion>(`${servicePath(project, service)}/backup-suggestion`),
			policies: (project: string, service: string) =>
				get<BackupPolicy[]>(`${servicePath(project, service)}/backup-policies`),
			createPolicy: (project: string, service: string, body: BackupPolicyBody) =>
				post<BackupPolicy>(`${servicePath(project, service)}/backup-policies`, body),
			updatePolicy: (id: string, body: BackupPolicyBody) => put<BackupPolicy>(`/backup-policies/${seg(id)}`, body),
			removePolicy: (id: string) => del(`/backup-policies/${seg(id)}`),
			/** Backs up now, on every node of the service. */
			run: (id: string) => post<Backup[]>(`/backup-policies/${seg(id)}/run`),
			destinations: () => get<BackupDestination[]>('/backup-destinations'),
			createDestination: (body: BackupDestinationBody) => post<BackupDestination>('/backup-destinations', body),
			updateDestination: (id: string, body: BackupDestinationBody) =>
				put<BackupDestination>(`/backup-destinations/${seg(id)}`, body),
			removeDestination: (id: string) => del(`/backup-destinations/${seg(id)}`)
		},
		shedding: {
			status: () => get<SheddingStatus>('/shedding/status'),
			policy: () => get<SheddingPolicyResponse>('/shedding/policy'),
			setPolicy: (policy: SheddingPolicy) => put<SheddingPolicyResponse>('/shedding/policy', policy),
			resetPolicy: () => del<SheddingPolicyResponse>('/shedding/policy'),
			releaseAll: () => post<SheddingStatus>('/shedding/release-all'),
			pause: () => post<SheddingStatus>('/shedding/pause'),
			resume: () => post<SheddingStatus>('/shedding/resume')
		}
	};
}

export type Api = ReturnType<typeof makeApi>;

/** SSE endpoint URLs (consumed with `EventSource`). */
export const streams = {
	events: (base: string) => `${base}/events`,
	/** A build's log: the stored lines, then new ones until it ends. */
	buildLogs: (base: string, id: string) => `${base}/builds/${seg(id)}/logs`,
	logs: (
		base: string,
		project: string,
		service: string,
		opts: { follow: boolean; tail?: number; since?: number; node?: string }
	): string => {
		const params = new URLSearchParams({ follow: String(opts.follow) });
		if (opts.tail !== undefined) params.set('tail', String(opts.tail));
		if (opts.since !== undefined) params.set('since', String(opts.since));
		if (opts.node) params.set('node', opts.node);
		return `${base}${servicePath(project, service)}/logs?${params.toString()}`;
	}
};
