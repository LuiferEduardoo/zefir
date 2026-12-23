import type { MetricSeries, NodeInfo } from './api/types.ts';
import { t, tv } from './i18n/i18n.svelte.ts';
import { validateSlug } from './validation.ts';

export type NodeTone = 'success' | 'warning' | 'danger' | 'neutral';

/**
 * The tone of a node's status dot: green while the Control Plane reaches it and
 * its heartbeats arrive, amber when it is reached but its heartbeats stopped,
 * red when it is offline, grey before its first connection or once revoked.
 */
export function nodeTone(node: NodeInfo): NodeTone {
	if (node.status === 'pending' || node.status === 'revoked') return 'neutral';
	if (!node.connected) return 'danger';
	return node.heartbeat?.status === 'lost' ? 'warning' : 'success';
}

/** The label next to the dot: the session status, plus a lost heartbeat. */
export function nodeLabel(node: NodeInfo): string {
	const status = tv('state', node.status);
	return node.connected && node.heartbeat?.status === 'lost' ? t('ops.node.heartbeatsLost', { status }) : status;
}

/** When the node was last heard from: its latest heartbeat or session activity. */
export function lastSeen(node: NodeInfo): number | null {
	return node.heartbeat?.last_seen ?? node.last_seen_at;
}

/** Applies a `node_liveness` event to the nodes it names (unknown nodes are left to the next load). */
export function applyLiveness(
	nodes: readonly NodeInfo[],
	event: { node: string; status: 'online' | 'lost'; at: number }
): NodeInfo[] {
	return nodes.map((n) =>
		n.name === event.node ? { ...n, heartbeat: { status: event.status, last_seen: event.at } } : n
	);
}

export const DAY = 86_400_000;

/** A certificate expiring within this many days is flagged. */
export const CERT_WARN_DAYS = 7;

export interface CertificateState {
	tone: NodeTone;
	label: string;
}

/**
 * How a node's certificate looks at `now`: none (the local node, or before
 * enrollment), expired, expiring soon (renewal is due but did not happen) or valid.
 */
export function certificateState(node: Pick<NodeInfo, 'cert_not_after'>, now: number): CertificateState {
	const notAfter = node.cert_not_after;
	if (notAfter === null) return { tone: 'neutral', label: t('ops.cert.none') };
	if (notAfter <= now) return { tone: 'danger', label: t('ops.cert.expired') };
	const days = Math.floor((notAfter - now) / DAY);
	if (days < CERT_WARN_DAYS)
		return { tone: 'warning', label: days < 1 ? t('ops.cert.expiresToday') : t('ops.cert.expiresIn', { days }) };
	return { tone: 'success', label: t('ops.cert.validFor', { days }) };
}

/** The latest host usage of a node, in percent. */
export interface HostUsage {
	at: number;
	cpu: number | null;
	memory: number | null;
	/** The fullest disk mount (`disk_used_percent:<mount>`). */
	disk: number | null;
	diskMount: string | null;
}

const DISK_PREFIX = 'disk_used_percent:';

/** Host usage from one sample of host metric values (a live `metrics` event). */
export function hostUsage(at: number, values: Record<string, number>): HostUsage {
	let disk: number | null = null;
	let diskMount: string | null = null;
	for (const [name, value] of Object.entries(values)) {
		if (!name.startsWith(DISK_PREFIX) || !Number.isFinite(value)) continue;
		if (disk === null || value > disk) {
			disk = value;
			diskMount = name.slice(DISK_PREFIX.length);
		}
	}
	const finite = (v: number | undefined) => (v !== undefined && Number.isFinite(v) ? v : null);
	return { at, cpu: finite(values.cpu_percent), memory: finite(values.memory_percent), disk, diskMount };
}

/** Host usage from the last point of a metric series (averages), or null when it is empty. */
export function lastUsage(series: MetricSeries | null | undefined): HostUsage | null {
	const last = series?.points.at(-1);
	if (!last) return null;
	return hostUsage(last.at, Object.fromEntries(Object.entries(last.values).map(([k, v]) => [k, v.avg])));
}

/** The tone of a usage gauge: amber from 75 %, red from 90 %. */
export function usageTone(percent: number | null): NodeTone {
	if (percent === null) return 'neutral';
	if (percent >= 90) return 'danger';
	if (percent >= 75) return 'warning';
	return 'success';
}

/**
 * Parses a list of node names or tags typed as text (separated by commas or
 * spaces): each follows the slug rules; repeated ones are merged and the
 * result is sorted.
 */
export function parseSlugList(text: string): { values: string[]; error: string | null } {
	const values = [...new Set(text.split(/[\s,]+/).filter(Boolean))].sort();
	for (const value of values) {
		const error = validateSlug(value);
		if (error) return { values, error: `"${value}": ${error}` };
	}
	return { values, error: null };
}

/** Nodes that can run services: every node that is not revoked. */
export const activeNodes = (nodes: readonly NodeInfo[]): NodeInfo[] => nodes.filter((n) => n.status !== 'revoked');
