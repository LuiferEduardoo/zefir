<script lang="ts">
	import type { NodeInfo } from '../../api/types.ts';
	import { t } from '../../i18n/i18n.svelte.ts';
	import { certificateState, lastSeen, nodeLabel, nodeTone, type HostUsage } from '../../nodes.ts';
	import Badge from '../atoms/Badge.svelte';
	import StatusDot from '../atoms/StatusDot.svelte';
	import Time from '../atoms/Time.svelte';
	import UsageMeter from '../molecules/UsageMeter.svelte';

	interface Props {
		nodes: readonly NodeInfo[];
		/** Latest host usage by node name (missing: not reported yet). */
		usage: Readonly<Record<string, HostUsage>>;
		now: number;
	}

	let { nodes, usage, now }: Props = $props();

	/** A message split around its `{placeholders}`, which the markup fills with elements. */
	const parts = (message: string): string[] => message.split(/(\{\w+\})/).filter(Boolean);
</script>

{#if nodes.length === 0}
	<p class="muted small">
		{#each parts(t('ops.fleet.empty')) as part, i (i)}{#if part === '{flag}'}<code>--with-agent</code
				>{:else}{part}{/if}{/each}
	</p>
{:else}
	<div class="table-wrap">
		<table>
			<thead>
				<tr>
					<th>{t('ops.node')}</th>
					<th>{t('ops.status')}</th>
					<th>{t('ops.cpu')}</th>
					<th>{t('ops.memory')}</th>
					<th>{t('ops.disk')}</th>
					<th>{t('ops.fleet.version')}</th>
					<th>{t('ops.certificate')}</th>
					<th>{t('ops.lastSeen')}</th>
				</tr>
			</thead>
			<tbody>
				{#each nodes as node (node.id)}
					<tr class={{ revoked: node.status === 'revoked' }}>
						<td>
							<a href="/fleet/{encodeURIComponent(node.name)}"><strong>{node.name}</strong></a>
							{#if node.local}<Badge tone="accent" title={t('ops.node.localTitle')}>{t('ops.node.local')}</Badge>{/if}
							{#if node.tags.length}
								<div class="tags">{#each node.tags as tag (tag)}<Badge>{tag}</Badge>{/each}</div>
							{/if}
						</td>
						<td>
							<span class="status">
								<StatusDot tone={nodeTone(node)} label={nodeLabel(node)} />
								<span class="small">{nodeLabel(node)}</span>
							</span>
						</td>
						<td><UsageMeter label={t('ops.cpu')} percent={usage[node.name]?.cpu ?? null} /></td>
						<td><UsageMeter label={t('ops.memory')} percent={usage[node.name]?.memory ?? null} /></td>
						<td>
							<UsageMeter
								label={t('ops.disk')}
								percent={usage[node.name]?.disk ?? null}
								title={usage[node.name]?.diskMount
									? t('ops.fleet.fullestMount', { mount: usage[node.name]?.diskMount ?? '' })
									: undefined}
							/>
						</td>
						<td class="small mono">{node.agent_version ?? '—'}</td>
						<td class="small">
							{#if node.cert_not_after === null}
								<span class="muted">{node.local ? t('ops.cert.notNeeded') : t('ops.cert.none')}</span>
							{:else}
								<Badge tone={certificateState(node, now).tone}>{certificateState(node, now).label}</Badge>
							{/if}
						</td>
						<td class="small"><Time at={lastSeen(node)} /></td>
					</tr>
				{/each}
			</tbody>
		</table>
	</div>
{/if}

<style>
	.tags {
		display: flex;
		flex-wrap: wrap;
		gap: 0.25rem;
		margin-top: 0.2rem;
	}
	.status {
		display: inline-flex;
		align-items: center;
		gap: 0.4rem;
		white-space: nowrap;
	}
	.revoked {
		opacity: 0.6;
	}
</style>
