import type { NodeInfo } from './api/types.ts';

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
	return node.connected && node.heartbeat?.status === 'lost' ? `${node.status}, heartbeats lost` : node.status;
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
