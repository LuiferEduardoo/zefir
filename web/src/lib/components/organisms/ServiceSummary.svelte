<script lang="ts">
	import type { Service, ServiceHealth } from '../../api/types.ts';
	import Badge from '../atoms/Badge.svelte';
	import Time from '../atoms/Time.svelte';

	interface Props {
		service: Service;
		health: ServiceHealth | null;
	}

	let { service, health }: Props = $props();

	const healthTone = $derived(
		health?.state === 'healthy' ? 'success' : health?.state === 'unhealthy' ? 'danger' : 'neutral'
	);
</script>

<dl class="summary">
	<div>
		<dt>State</dt>
		<dd class="row">
			<Badge tone={service.desired_state === 'running' ? 'success' : 'neutral'}>{service.desired_state}</Badge>
			{#if service.shed}<Badge tone="warning" title="Stopped by Priority Shedding to protect the node">shed</Badge>{/if}
		</dd>
	</div>
	<div>
		<dt>Health</dt>
		<dd class="row">
			{#if health && health.monitored !== false}
				<Badge tone={healthTone}>{health.state}</Badge>
				{#if health.crash_looping}<Badge tone="danger">crash looping</Badge>{/if}
				{#if health.since}<span class="small muted">since <Time at={health.since} /></span>{/if}
			{:else}
				<span class="muted small">not monitored</span>
			{/if}
		</dd>
	</div>
	<div>
		<dt>Image</dt>
		<dd class="mono small break">{service.image}</dd>
	</div>
	<div>
		<dt>Tier</dt>
		<dd>{service.tier}</dd>
	</div>
	<div>
		<dt>Port</dt>
		<dd>{service.port ?? 'internal'}</dd>
	</div>
	<div>
		<dt>Domains</dt>
		<dd class="break">
			{#each service.domains as domain, i (domain)}
				{#if i > 0},
				{/if}<a href="https://{domain}" target="_blank" rel="noopener noreferrer">{domain}</a>
			{:else}
				<span class="muted">none</span>
			{/each}
		</dd>
	</div>
	{#if health?.last_error}
		<div class="wide">
			<dt>Last health error</dt>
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
</style>
