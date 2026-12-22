<script lang="ts">
	import type { NodeInfo } from '../../api/types.ts';
	import { certificateState, nodeLabel, nodeTone } from '../../nodes.ts';
	import Badge from '../atoms/Badge.svelte';
	import StatusDot from '../atoms/StatusDot.svelte';
	import Time from '../atoms/Time.svelte';

	interface Props {
		node: NodeInfo;
		now: number;
	}

	let { node, now }: Props = $props();

	const cert = $derived(certificateState(node, now));
</script>

<dl class="summary">
	<div>
		<dt>Status</dt>
		<dd class="row">
			<StatusDot tone={nodeTone(node)} label={nodeLabel(node)} />
			<span>{nodeLabel(node)}</span>
			{#if node.local}<Badge tone="accent">local</Badge>{/if}
		</dd>
	</div>
	<div>
		<dt>Connected</dt>
		<dd>{node.connected ? 'yes' : 'no'}</dd>
	</div>
	<div>
		<dt>Agent version</dt>
		<dd class="mono">{node.agent_version ?? '—'}</dd>
	</div>
	<div>
		<dt>Last seen</dt>
		<dd><Time at={node.heartbeat?.last_seen ?? node.last_seen_at} /></dd>
	</div>
	<div>
		<dt>Heartbeats</dt>
		<dd>{node.heartbeat ? node.heartbeat.status : 'not monitored'}</dd>
	</div>
	<div>
		<dt>Registered</dt>
		<dd><Time at={node.created_at} absolute /></dd>
	</div>
	<div>
		<dt>Certificate</dt>
		<dd class="row">
			{#if node.cert_not_after === null}
				<span class="muted">{node.local ? 'not needed (local node)' : 'none'}</span>
			{:else}
				<Badge tone={cert.tone}>{cert.label}</Badge>
				<span class="small muted">until <Time at={node.cert_not_after} absolute /></span>
			{/if}
		</dd>
	</div>
	{#if node.cert_fingerprint}
		<div class="wide">
			<dt>Certificate fingerprint (SHA-256)</dt>
			<dd class="mono small break">{node.cert_fingerprint}</dd>
		</div>
	{/if}
</dl>

<style>
	.summary {
		display: grid;
		grid-template-columns: repeat(auto-fit, minmax(min(100%, 180px), 1fr));
		gap: 0.75rem 1.25rem;
		margin: 0;
	}
	.wide {
		grid-column: 1 / -1;
	}
	dt {
		font-size: 0.78rem;
		font-weight: 600;
		text-transform: uppercase;
		letter-spacing: 0.03em;
		color: var(--text-muted);
	}
	dd {
		margin: 0.15rem 0 0;
	}
</style>
