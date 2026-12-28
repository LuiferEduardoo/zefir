// Types of the Zefir HTTP API (`/api/v1`), mirroring docs/api.md.
// Timestamps are Unix milliseconds.

export type Scope = 'read' | 'deploy' | 'admin';

export interface User {
	id: string;
	username: string;
	/** The highest scope of the user's sessions. */
	role: Scope;
	created_at: number;
	updated_at?: number;
}

export interface Principal {
	kind: 'user' | 'token';
	user: User | null;
	token: { id: string; name: string } | null;
	scopes: Scope[];
	/** Present for sessions only. */
	csrf_token?: string | null;
	expires_at: number | null;
}

export interface AuthStatus {
	setup_required: boolean;
}

export interface SessionInfo {
	id: string;
	created_at: number;
	last_seen_at: number;
	expires_at: number;
	ip: string | null;
	user_agent: string | null;
	current: boolean;
}

export interface ApiToken {
	id: string;
	name: string;
	scopes: Scope[];
	created_at: number;
	expires_at: number | null;
	last_used_at: number | null;
	user_id: string | null;
}

export interface CreatedApiToken extends ApiToken {
	token: string;
}

export interface AuditActor {
	kind: 'user' | 'token' | 'webhook' | 'system' | 'anonymous';
	id: string | null;
	name: string | null;
}

export interface AuditEntry {
	id: number;
	at: number;
	actor: AuditActor;
	action: string;
	target: string;
	ip: string | null;
	status: number | null;
	details: Record<string, unknown>;
}

export interface Project {
	id: string;
	/** Immutable slug used in URLs, container and network names. */
	name: string;
	/** Optional label shown instead of `name`; `null` when unset. */
	display_name?: string | null;
	internal_network: boolean;
	created_at: number;
}

export type Tier = 'critical' | 'normal' | 'expendable';
export const TIERS: readonly Tier[] = ['critical', 'normal', 'expendable'];

export interface Probe {
	kind: 'http' | 'tcp';
	/** `null` in responses for TCP probes. */
	path?: string | null;
	port?: number | null;
	interval_ms?: number;
	timeout_ms?: number;
	healthy_threshold?: number;
	unhealthy_threshold?: number;
}

/** Request body of `POST`/`PUT …/services`. */
export interface ServiceBody {
	name?: string;
	image: string;
	tier?: Tier;
	port?: number;
	/** In a `PUT`, `null` keeps the current value. */
	env?: Record<string, string | null>;
	secrets?: string[];
	probe?: Probe;
	stop_grace_secs?: number;
	migrate_cmd?: string[];
	/** Argv replacing the image's `CMD`. Absent in a `PUT` keeps the current one; `[]` removes it. */
	command?: string[];
	domains?: string[];
	/**
	 * `node:<name>` or `tags:<tag>,<tag>`; `null` removes it (the default node).
	 * Absent in a `PUT` keeps the current placement.
	 */
	placement?: string | null;
	/** Absent (or `null`) in a `PUT` keeps the current volumes; `[]` removes them. */
	volumes?: Volume[] | null;
	/**
	 * Where the image comes from. Absent in a `PUT` keeps the current source;
	 * `null` or `{type: 'image'}` switches back to images.
	 */
	source?: ServiceSourceBody | null;
}

/** Storage mounted into a service's containers. */
export interface Volume {
	/** A Docker volume name or, when it starts with `/`, a host path (bind mount). */
	source: string;
	/** Absolute path inside the container. */
	target: string;
	read_only?: boolean;
}

export interface Service {
	id: string;
	project_id: string;
	name: string;
	image: string;
	tier: Tier;
	port: number | null;
	/** Plain env variable names only: values are never returned. */
	env: string[];
	secrets: string[];
	probe: Probe | null;
	stop_grace_secs: number;
	migrate_cmd: string[] | null;
	domains: string[];
	/** `node:<name>`, `tags:<tag>,<tag>` (sorted) or `null` for the default node. */
	placement: string | null;
	/** Mounted storage, in order. */
	volumes: Volume[];
	/** Argument vector replacing the image's `CMD`; `null` (or absent on older servers) keeps the image's. */
	command?: string[] | null;
	/** How other services of the project connect to it (catalog databases); `null` otherwise. */
	connection?: ServiceConnection | null;
	desired_state: string;
	shed: boolean;
	created_at: number;
	updated_at: number;
	/** Each placed node's view of the service (`GET` of one service only). */
	instances?: ServiceInstance[];
	/** Where the image comes from (absent on older servers: images). */
	source?: ServiceSource;
	/** The last build of a service built from GitHub; `null` otherwise. */
	last_build?: Build | null;
}

/** How clients connect to a service (set by the catalog for databases). */
export interface ServiceConnection {
	/** URL scheme (`postgresql`, `mysql`, `redis`, …). */
	scheme: string;
	/** The service's host name on the project network. */
	host: string;
	port: number;
	username: string | null;
	database: string | null;
	/** Query string without the `?`. */
	params: string | null;
	/** The full URL with `<password>` in place of the password. */
	url: string;
	/** The service secret holding the password. */
	password_secret: string | null;
	/** The project secret holding the full URL (with the password). */
	url_secret: string | null;
}

export type InstanceState = 'running' | 'unmonitored' | 'shed' | 'offline' | 'unknown';

export interface ServiceInstance {
	node: string;
	state: InstanceState;
	health: HealthState | null;
}

export interface MaskedSecret {
	key: string;
	scope: 'project' | 'service';
	value: string;
	created_at: number;
	updated_at: number;
}

/** Credentials for a private container registry; the password is never returned. */
export interface RegistryCredential {
	/** Normalized registry host, e.g. `ghcr.io`, `docker.io`, `registry.example.com:5000`. */
	host: string;
	username: string;
	created_at: number;
	updated_at: number;
}

/** Body of `PUT /registries/{host}`. */
export interface RegistryCredentialBody {
	username: string;
	password: string;
}

// ---- Service catalog -----------------------------------------------------

/** A text in every dashboard language. */
export interface LocalizedText {
	en: string;
	es: string;
}

export type TemplateCategory =
	| 'database'
	| 'automation'
	| 'cms'
	| 'analytics'
	| 'monitoring'
	| 'storage'
	| 'devtools'
	| 'security'
	| 'communication'
	| 'productivity'
	| 'ai'
	| 'search'
	| 'messaging'
	| 'admin';

/** A value the user gives when instantiating a template. */
export interface TemplateInput {
	key: string;
	kind: 'text' | 'email';
	label: LocalizedText;
	required: boolean;
	default: string | null;
}

/** One service a template creates. */
export interface TemplateService {
	name: string;
	image: string;
	port: number | null;
	/** Whether it gets the domain (HTTPS through Caddy). */
	public: boolean;
	depends_on: string[];
	/** URL scheme of a service clients connect to (databases), else `null`. */
	connection: string | null;
}

/** `GET /templates/{id}`. */
export interface Template {
	id: string;
	name: string;
	/** One of `TemplateCategory`; unknown values are shown as they are. */
	category: string;
	description: LocalizedText;
	notes: LocalizedText | null;
	website: string;
	docs: string;
	/** The template's SVG logo, served by the Control Plane (absent from older servers). */
	logo_url?: string;
	tags: string[];
	/** True when a service is public: instantiating it requires a domain. */
	needs_domain: boolean;
	inputs: TemplateInput[];
	/** Names of the secrets generated at instantiation (never values). */
	secrets: string[];
	services: TemplateService[];
}

/** Body of `POST /templates/{id}/instantiate`. */
export interface InstantiateBody {
	project: string;
	display_name?: string;
	domain?: string;
	node?: string;
	inputs?: Record<string, string>;
}

/** A generated secret: its value appears in this response only. */
export interface GeneratedSecret {
	name: string;
	value: string;
	/** Where it is used, as `service/VARIABLE`. */
	used_by: string[];
}

/** `201` answer of `POST /templates/{id}/instantiate`. */
export interface Instantiation {
	project: Project;
	services: Service[];
	secrets: GeneratedSecret[];
	/** Services grouped in levels, deployed one level after another. */
	deploy_order: string[][];
}

/** Decisions about a service of a Compose file. */
export interface ComposeServiceChoices {
	domains?: string[];
	port?: number;
	/** `0` for no probe. */
	probe_port?: number;
	/** By variable, whether it is stored as a secret. */
	secrets?: Record<string, boolean>;
}

/** Body of `POST /compose/preview` and, with its `digest`, of `POST /compose/import`. */
export interface ComposeBody {
	project: string;
	display_name?: string;
	node?: string;
	file: string;
	env?: string;
	env_files?: Record<string, string>;
	profiles?: string[];
	services?: Record<string, ComposeServiceChoices>;
	empty_volumes?: string[];
	host_paths?: string[];
	digest?: string;
}

export type ComposeLevel = 'blocker' | 'warning' | 'note';

/** Something the import says about the file; `code` is stable, `message` English. */
export interface ComposeFinding {
	level: ComposeLevel;
	code: string;
	service: string | null;
	line: number | null;
	params: Record<string, string>;
	message: string;
}

export interface ComposeVariable {
	name: string;
	secret: boolean;
	/** Why it looks like a credential: by itself, or because one was put into it. */
	detected: 'looks' | 'built' | null;
	empty: boolean;
	/** `null` for a secret or what looks like one. */
	value: string | null;
}

/** A service an import would create. */
export interface ComposeService {
	name: string;
	line: number;
	image: string | null;
	command: string[] | null;
	command_hidden: boolean;
	variables: ComposeVariable[];
	volumes: Volume[];
	/** The TCP ports the file mentions. */
	ports: number[];
	port: number | null;
	domains: string[];
	/** From its Traefik labels. */
	suggested_domains: string[];
	probe_port: number | null;
	stop_grace_secs: number | null;
	deploy_strategy: string;
	depends_on: string[];
	/** Those of `depends_on` the file does not state. */
	inferred: string[];
}

/** Answer of `POST /compose/preview`. */
export interface ComposePreview {
	project: string;
	suggested_name: string | null;
	blocked: boolean;
	/** Names this plan for the import; `null` with blockers or conflicts. */
	digest: string | null;
	/** What is in the way outside of the file (English). */
	conflicts: string[];
	findings: ComposeFinding[];
	hidden_findings: number;
	services: ComposeService[];
	skipped: string[];
	profiles: string[];
	deploy_order: string[][];
	internal_network: boolean;
	env_files: { path: string; required: boolean; supplied: boolean }[];
	/** Paths that can start as an empty volume, and whether they do. */
	empty_volumes: Record<string, boolean>;
	/** Paths of the server, and whether they are confirmed. */
	host_paths: Record<string, boolean>;
}

/** `201` answer of `POST /compose/import`. */
export type ComposeImported = Omit<Instantiation, 'secrets'>;

export type DeploymentStatus =
	| 'queued'
	| 'pulling'
	| 'migrating'
	| 'starting_candidate'
	| 'probing'
	| 'cutting_over'
	| 'draining'
	| 'succeeded'
	| 'rolling_back'
	| 'failed';

export interface ServiceRef {
	id: string;
	project: string;
	name: string;
}

export interface Deployment {
	id: string;
	service_id: string;
	release_id: string;
	status: DeploymentStatus;
	trigger: 'manual' | 'webhook' | 'rollback';
	started_at: number;
	finished_at: number | null;
	error: string | null;
	image?: string | null;
	/** The node it runs on (`null` for deployments recorded before the fleet). */
	node_id?: string | null;
	/** The name of its node (absent without one). */
	node?: string;
	/** The rollout it belongs to. */
	rollout_id?: string | null;
	/** Only in `GET /deployments`. */
	service?: ServiceRef;
}

/** Narrows a deploy or rollback to some of the service's nodes. */
export interface DeploymentTargets {
	/** Keep the placed nodes with one of these names. */
	nodes?: string[];
	/** Keep the placed nodes carrying all of these tags. */
	tags?: string[];
}

export type RolloutStatus = 'running' | 'succeeded' | 'partial' | 'failed';

/** One node's deployment in the `202` answer of a deploy or rollback. */
export interface RolloutDeploymentRef {
	deployment_id: string;
	node: string | null;
	status: DeploymentStatus;
	error: string | null;
	url: string;
}

/** `GET /rollouts/{id}`. */
export interface Rollout {
	id: string;
	status: RolloutStatus;
	service: ServiceRef;
	release_id: string;
	image: string;
	trigger: Deployment['trigger'];
	started_at: number;
	finished_at: number | null;
	/** One deployment per node, by node name. */
	deployments: Deployment[];
}

export interface DeploymentEvent {
	status: DeploymentStatus;
	message: string;
	/**
	 * The redacted tail of a failed container's output (migration or
	 * candidate); `null`, or absent from older servers, otherwise.
	 */
	output?: string | null;
	at: number;
}

export interface DeploymentAccepted {
	deployment_id: string;
	status: DeploymentStatus;
	url: string;
	rollout?: { id: string; status: RolloutStatus; url: string; deployments: RolloutDeploymentRef[] };
}

export interface Release {
	id: string;
	image: string;
	digest: string | null;
	created_at: number;
	deployed_at: number | null;
}

export interface MetricValue {
	avg: number;
	min: number;
	max: number;
	samples: number;
}

export interface MetricPoint {
	at: number;
	values: Record<string, MetricValue>;
}

export interface MetricSeries {
	subject: string;
	resolution: 'raw' | '1m';
	points: MetricPoint[];
}

export type HealthState = 'unknown' | 'healthy' | 'unhealthy';

export interface ServiceHealth {
	service?: ServiceRef;
	state: HealthState;
	monitored?: boolean;
	since?: number | null;
	last_checked?: number | null;
	last_error?: string | null;
	consecutive_failures?: number;
	restarts?: number;
	crash_looping?: boolean;
}

export type NodeStatus = 'pending' | 'online' | 'offline' | 'revoked';

export interface NodeHeartbeat {
	status: 'online' | 'lost';
	last_seen: number;
}

/** A node of `GET /nodes`. */
export interface NodeInfo {
	id: string;
	name: string;
	tags: string[];
	/** The Control Plane's view of its session. */
	status: NodeStatus;
	local: boolean;
	agent_version: string | null;
	last_seen_at: number | null;
	cert_fingerprint: string | null;
	cert_not_after: number | null;
	created_at: number;
	/** The Control Plane reaches the node right now. */
	connected: boolean;
	/** The monitoring hub's view of its heartbeats. */
	heartbeat: NodeHeartbeat | null;
}

/** `GET /nodes/{node}`: the node and the services placed on it. */
export interface NodeDetail extends NodeInfo {
	services: ServiceRef[];
}

/** A node enrollment token (never its value). */
export interface EnrollToken {
	id: string;
	/** The enrolled node's name; `null` lets the agent choose it. */
	node_name: string | null;
	tags: string[];
	created_by: string | null;
	created_at: number;
	expires_at: number;
	used_at: number | null;
	node_id: string | null;
}

/** `POST /nodes/enroll-tokens`: the token, shown only once. */
export interface CreatedEnrollToken extends EnrollToken {
	token: string;
	/** SHA-256 of the internal CA, pinned by the agent. */
	ca_sha256: string;
	/** `null` without `grpc.server_names`. */
	grpc_url: string | null;
	/** `null` when `grpc_url` is. */
	install_command: string | null;
	note: string;
}

export interface EnrollTokenBody {
	name?: string;
	tags?: string[];
	ttl_secs?: number;
}

export type Severity = 'info' | 'warning' | 'critical';
export const SEVERITIES: readonly Severity[] = ['info', 'warning', 'critical'];

export interface Alert {
	id: string;
	kind: string;
	severity: Severity;
	status: 'firing' | 'resolved';
	fingerprint: string;
	node: string | null;
	service: ServiceRef | null;
	title: string;
	message: string;
	created_at: number;
	resolved_at: number | null;
	notified_at: number | null;
	suppressed: 'cooldown' | 'rate_limited' | 'unnotified' | null;
}

export type ChannelKind = 'telegram' | 'discord' | 'slack';

export type ChannelConfig =
	| { kind: 'telegram'; bot_token: string; chat_id: string }
	| { kind: 'discord'; webhook_url: string }
	| { kind: 'slack'; webhook_url: string };

export interface AlertChannel {
	id: string;
	name: string;
	kind: ChannelKind;
	enabled: boolean;
	min_severity: Severity;
	target: string;
	created_at: number;
	updated_at: number;
}

export interface AlertChannelCreate {
	name: string;
	config: ChannelConfig;
	enabled?: boolean;
	min_severity?: Severity;
}

export type AlertChannelPatch = Partial<AlertChannelCreate>;

export interface SheddingLevels {
	memory_percent: number;
	cpu_percent: number;
	sustain_secs: number;
}

export interface SheddingPolicy {
	enabled: boolean;
	expendable: SheddingLevels;
	normal: SheddingLevels;
	recovery: SheddingLevels;
	cooldown_secs: number;
	stagger_secs: number;
}

export interface SheddingPolicyResponse {
	source: 'config' | 'api';
	policy: SheddingPolicy;
}

export type SheddingPhase = 'normal' | 'shedding_t3' | 'shedding_t2' | 'recovering';

export interface ShedService extends ServiceRef {
	tier: Tier;
	since: number;
}

export interface SheddingStatus {
	enabled: boolean;
	paused: boolean;
	phase: SheddingPhase;
	since: number;
	last_transition_at: number | null;
	last_action: { kind: 'stop' | 'restore' | 'release'; at: number; services: ServiceRef[] } | null;
	shed: ShedService[];
	pinned: string[];
	restored: ServiceRef[];
	policy_source: 'config' | 'api';
}

// ---- Server-Sent Events -------------------------------------------------

export interface LogLine {
	/** The node that produced it (absent on older servers). */
	node: string | null;
	stream: 'stdout' | 'stderr';
	line: string;
	at: number | null;
}

export interface LogEnd {
	reason: 'eof' | 'error';
	error?: string;
}

export interface MetricsEvent {
	node: string;
	at: number;
	host: Record<string, number> | null;
	services: { service: ServiceRef; values: Record<string, number> }[];
}

export interface HealthChangedEvent {
	node: string;
	at: number;
	service: ServiceRef;
	from: HealthState;
	to: HealthState;
	reason: string | null;
}

export interface CrashLoopEvent {
	node: string;
	at: number;
	service: ServiceRef;
	crashes: number;
	window_secs: number;
}

export interface CrashLoopRecoveredEvent {
	node: string;
	at: number;
	service: ServiceRef;
}

export interface DiskUsageEvent {
	node: string;
	at: number;
	mount: string;
	used_percent: number;
	threshold: number;
	raised: boolean;
}

export interface AutoRestartedEvent {
	node: string;
	at: number;
	service: ServiceRef;
	attempt: number;
	error: string | null;
}

export interface SheddingEvent {
	node: string;
	at: number;
	active: boolean;
	services: ServiceRef[];
}

export interface NodeLivenessEvent {
	node: string;
	status: 'lost' | 'online';
	at: number;
}

export interface LaggedEvent {
	skipped: number;
}

// --- Backups ---------------------------------------------------------------------

export type BackupEngine = 'postgres' | 'mysql' | 'mariadb' | 'mongodb';

/** A backup, or a restore (`kind: 'restore'`). */
export interface Backup {
	id: string;
	kind: 'scheduled' | 'manual' | 'pre_restore' | 'restore';
	policy_id: string | null;
	project: string;
	service: string;
	service_id: string;
	/** `null` once the node is gone. */
	node: string | null;
	engine: BackupEngine;
	/** `null`: every database. */
	database: string | null;
	/** `local` (the node's disk) or a destination's id. */
	destination: string;
	/** Always `null` in live events. */
	destination_name: string | null;
	key: string;
	status: 'queued' | 'running' | 'succeeded' | 'failed';
	phase: string | null;
	size: number | null;
	sha256: string | null;
	error: string | null;
	source_id: string | null;
	requested_by: string | null;
	restorable: boolean;
	created_at: number;
	started_at: number | null;
	finished_at: number | null;
	deleting: boolean;
	delete_error: string | null;
}

export interface BackupPolicyBody {
	engine: BackupEngine;
	database: string | null;
	username: string;
	/** Name of the secret with the password. */
	password_key: string;
	destination: string;
	/** `manual`, `daily HH:MM` or `weekly <day> HH:MM`, UTC. */
	schedule: string;
	keep: number;
}

export interface BackupPolicy extends BackupPolicyBody {
	id: string;
	service_id: string;
	next_run_at: number | null;
	created_at: number;
	updated_at: number;
}

export interface BackupSuggestion {
	engine: BackupEngine | null;
	database: string | null;
	username: string | null;
	password_key: string | null;
}

export interface BackupDestinationFields {
	name: string;
	endpoint: string;
	region: string;
	bucket: string;
	prefix: string | null;
	access_key_id: string;
	addressing: 'path' | 'virtual_host';
}

export interface BackupDestination extends BackupDestinationFields {
	id: string;
	created_at: number;
	updated_at: number;
}

export interface BackupDestinationBody extends BackupDestinationFields {
	/** Write-only; the stored one stays without it. */
	secret_access_key?: string;
}

export interface RestoreBody {
	/** `project/service`. */
	target: string;
	/** The same as `target`, as typed by the user. */
	confirm: string;
	safety_backup: boolean;
}

export type LiveEvent =
	| { type: 'backup'; data: Backup }
	| { type: 'metrics'; data: MetricsEvent }
	| { type: 'health_changed'; data: HealthChangedEvent }
	| { type: 'crash_loop'; data: CrashLoopEvent }
	| { type: 'crash_loop_recovered'; data: CrashLoopRecoveredEvent }
	| { type: 'disk_usage'; data: DiskUsageEvent }
	| { type: 'auto_restarted'; data: AutoRestartedEvent }
	| { type: 'shedding'; data: SheddingEvent }
	| { type: 'alert'; data: Alert }
	| { type: 'node_liveness'; data: NodeLivenessEvent }
	| { type: 'lagged'; data: LaggedEvent };

export type LiveEventType = LiveEvent['type'];

export const LIVE_EVENT_TYPES: readonly LiveEventType[] = [
	'metrics',
	'health_changed',
	'crash_loop',
	'crash_loop_recovered',
	'disk_usage',
	'auto_restarted',
	'backup',
	'shedding',
	'alert',
	'node_liveness',
	'lagged'
];

/** The update mode (Settings → Updates). */
export type UpdateMode = 'automatic' | 'notify' | 'off';

/** The daily maintenance window, `HH:MM` UTC. */
export interface UpdateWindow {
	start: string;
	end: string;
}

/** Body and answer of `PUT /update/settings`. */
export interface UpdateSettings {
	mode: UpdateMode;
	window: UpdateWindow;
}

/** A published release. `notes` is Markdown source: shown as text. */
export interface ReleaseInfo {
	version: string;
	name: string;
	notes: string;
	url: string;
	published_at: string;
	installable: boolean;
}

/** One run of a host's privileged updater. */
export interface UpdateRun {
	id: string;
	from: string;
	to: string | null;
	phase:
		| 'requested'
		| 'downloading'
		| 'installing'
		| 'restarting'
		| 'checking'
		| 'succeeded'
		| 'rolling_back'
		| 'rolled_back'
		| 'failed';
	error: string | null;
	started_at: number;
	updated_at: number;
}

/** A remote node's agent and the update. */
export interface AgentUpdate {
	node: string;
	version: string | null;
	state: 'up_to_date' | 'behind' | 'unsupported' | 'offline' | 'updating' | 'updated' | 'failed';
	error: string | null;
}

/** `GET /update`. */
export interface UpdateStatus {
	current_version: string;
	status: 'up_to_date' | 'available' | 'major_upgrade' | 'not_installable';
	available: boolean;
	latest: ReleaseInfo | null;
	checked_at: number | null;
	check_error: string | null;
	check_enabled: boolean;
	settings: UpdateSettings;
	next_window_at: number | null;
	updater_installed: boolean;
	request: { version: string; requested_at: number } | null;
	last_run: UpdateRun | null;
	skipped_version: string | null;
	agents: AgentUpdate[];
	agents_updating: boolean;
}

// ---- GitHub sources and builds -------------------------------------------

/** A service built on the server from a GitHub repository. */
export interface GithubSource {
	type: 'github';
	/** Zefir's id of the GitHub App. */
	app_id: string;
	/** GitHub's installation id. */
	installation_id: number;
	/** `owner/name`. */
	repository: string;
	/** GitHub's repository id. */
	repository_id: number;
	branch: string;
	/** Relative to the repository root; default `Dockerfile` in the context. */
	dockerfile?: string;
	/** Build context directory; default the repository root. */
	context?: string;
	/** Plain configuration (`ARG` values), never secrets. */
	build_args?: Record<string, string>;
	/** Secret keys mounted with `RUN --mount=type=secret,id=<key>`. */
	build_secrets?: string[];
	/** Build and deploy every push (default `true`). */
	auto_deploy?: boolean;
}

export type ServiceSource = { type: 'image' } | GithubSource;

/** The `source` of a service body. */
export type ServiceSourceBody = ServiceSource;

/** `GET /github`. */
export interface GithubOverview {
	/** `[builds] enabled`. */
	enabled: boolean;
	/** Whether this Control Plane can build (all-in-one). */
	builds: boolean;
	/** `auth.public_url`; GitHub needs it to reach Zefir. */
	public_url: string | null;
	/** Where GitHub delivers pushes. */
	webhook_url: string | null;
	apps: GithubApp[];
}

/** A connected GitHub App (never its key or secrets). */
export interface GithubApp {
	/** Zefir's id. */
	id: string;
	/** GitHub's numeric app id. */
	app_id: number;
	slug: string;
	name: string;
	owner: string;
	html_url: string;
	created_at: number;
	installations: GithubInstallation[];
}

export interface GithubInstallation {
	/** GitHub's installation id. */
	id: number;
	account: string;
	/** `User` or `Organization`. */
	account_type: string;
	/** `all` or `selected`. */
	repository_selection: string;
	suspended: boolean;
	updated_at: number;
}

/** `POST /github/apps/manifest`: submitted as a form to `post_url`. */
export interface GithubManifest {
	post_url: string;
	manifest: Record<string, unknown>;
	state: string;
}

/** A repository an installation can read. */
export interface GithubRepository {
	id: number;
	full_name: string;
	default_branch: string;
	private: boolean;
}

export const BUILD_STATUSES = ['queued', 'fetching', 'building', 'succeeded', 'failed', 'cancelled'] as const;
export type BuildStatus = (typeof BUILD_STATUSES)[number];

export interface BuildCommit {
	sha: string;
	short_sha: string;
	message: string | null;
	author: string | null;
}

/** A build of a GitHub-source service. */
export interface Build {
	id: string;
	service_id: string;
	status: BuildStatus;
	trigger: 'push' | 'manual';
	commit: BuildCommit;
	branch: string;
	/** Deploy the image once built. */
	deploy: boolean;
	/** `zefir-build/<project>/<service>:<sha12>`. */
	image: string | null;
	image_id: string | null;
	release_id: string | null;
	/** The rollout that deploys the image. */
	rollout_id: string | null;
	error: string | null;
	created_at: number;
	started_at: number | null;
	finished_at: number | null;
}

/** The `end` event of a build log stream. */
export interface BuildLogEnd {
	status: BuildStatus | null;
	error: string | null;
	rollout_id: string | null;
}
