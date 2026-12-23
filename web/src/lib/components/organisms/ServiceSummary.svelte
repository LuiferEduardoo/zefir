<script lang="ts">
	import type { InstanceState, Service, ServiceHealth } from '../../api/types.ts';
	import { t, tv } from '../../i18n/i18n.svelte.ts';
	import { formatCommand } from '../../format.ts';
	import { describePlacement } from '../../service-form.ts';
	import Badge from '../atoms/Badge.svelte';
	import type { Tone } from '../atoms/tone.ts';
	import Time from '../atoms/Time.svelte';

	interface Props {
		service: Service;
		health: ServiceHealth | null;
	}

	let { service, health }: Props = $props();

	const instanceTone = (state: InstanceState, health: string | null): Tone =>
		state === 'running'
			? health === 'healthy'
				? 'success'
				: health === 'unhealthy'
					? 'danger'
					: 'neutral'
			: state === 'shed'
				? 'warning'
				: state === 'offline'
					? 'danger'
					: 'neutral';

	const healthTone = $derived(
		health?.state === 'healthy' ? 'success' : health?.state === 'unhealthy' ? 'danger' : 'neutral'
	);
</script>

<dl class="summary">
	<div>
		<dt>{t('workloads.state')}</dt>
		<dd class="row">
			<Badge tone={service.desired_state === 'running' ? 'success' : 'neutral'}>{tv('state', service.desired_state)}</Badge>
			{#if service.shed}<Badge tone="warning" title={t('workloads.shedTitle')}>{t('state.shed')}</Badge>{/if}
		</dd>
	</div>
	<div>
		<dt>{t('workloads.health')}</dt>
		<dd class="row">
			{#if health && health.monitored !== false}
				<Badge tone={healthTone}>{tv('state', health.state)}</Badge>
				{#if health.crash_looping}<Badge tone="danger">{t('workloads.crashLooping')}</Badge>{/if}
				{#if health.since}<span class="small muted">{t('workloads.since')} <Time at={health.since} /></span>{/if}
			{:else}
				<span class="muted small">{t('workloads.notMonitored')}</span>
			{/if}
		</dd>
	</div>
	<div>
		<dt>{t('workloads.image')}</dt>
		<dd class="mono small break">{service.image}</dd>
	</div>
	<div>
		<dt>{t('workloads.tier')}</dt>
		<dd>{tv('tier', service.tier)}</dd>
	</div>
	<div>
		<dt>{t('workloads.port')}</dt>
		<dd>{service.port ?? t('workloads.internal')}</dd>
	</div>
	<div>
		<dt>{t('workloads.domains')}</dt>
		<dd class="break">
			{#each service.domains as domain, i (domain)}
				{#if i > 0},
				{/if}<a href="https://{domain}" target="_blank" rel="noopener noreferrer">{domain}</a>
			{:else}
				<span class="muted">{t('workloads.none')}</span>
			{/each}
		</dd>
	</div>
	{#if service.command?.length}
		<div class="wide">
			<dt>{t('catalog.command')}</dt>
			<dd class="mono small break">{formatCommand(service.command)}</dd>
		</div>
	{/if}
	<div>
		<dt>{t('workloads.placement')}</dt>
		<dd>{describePlacement(service.placement)}</dd>
	</div>
	{#if service.instances?.length}
		<div class="wide">
			<dt>{t('workloads.nodes')}</dt>
			<dd class="row">
				{#each service.instances as instance (instance.node)}
					<a class="instance" href="/fleet/{encodeURIComponent(instance.node)}">
						{instance.node}
						<Badge tone={instanceTone(instance.state, instance.health)}>
							{tv('state', instance.state === 'running' ? (instance.health ?? 'running') : instance.state)}
						</Badge>
					</a>
				{/each}
			</dd>
		</div>
	{/if}
	{#if health?.last_error}
		<div class="wide">
			<dt>{t('workloads.lastHealthError')}</dt>
			<dd class="small break">{health.last_error}</dd>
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
	.instance {
		display: inline-flex;
		align-items: center;
		gap: 0.3rem;
	}
</style>
