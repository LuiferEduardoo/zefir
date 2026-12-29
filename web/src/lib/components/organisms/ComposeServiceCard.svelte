<script lang="ts">
	import type { ComposeFinding, ComposeService } from '../../api/types.ts';
	import { formatArgv } from '../../argv.ts';
	import type { ComposeErrors, ComposeServiceFields } from '../../compose.ts';
	import { t, tv } from '../../i18n/i18n.svelte.ts';
	import Badge from '../atoms/Badge.svelte';
	import Button from '../atoms/Button.svelte';
	import TextField from '../molecules/TextField.svelte';
	import ComposeFindings from './ComposeFindings.svelte';

	interface Props {
		service: ComposeService;
		/** Its warnings and notes. */
		findings: readonly ComposeFinding[];
		fields: ComposeServiceFields;
		errors?: NonNullable<ComposeErrors['ports']>[string];
	}

	let { service, findings, fields = $bindable(), errors }: Props = $props();

	const suggested = $derived(service.suggested_domains.join(' '));
</script>

<article aria-label={service.name}>
	<div class="row">
		<h3 class="mono">{service.name}</h3>
		<Badge tone={service.domains.length ? 'info' : 'neutral'}>
			{service.domains.length ? t('compose.public') : t('catalog.internal')}
		</Badge>
		<span class="small muted">{t('compose.line', { line: service.line })}</span>
	</div>
	<dl class="small">
		<dt>{t('compose.image')}</dt>
		<dd class="mono break">{service.image ?? t('compose.noImage')}</dd>
		{#if service.command_hidden}
			<dt>{t('compose.command')}</dt>
			<dd class="muted">{t('compose.commandHidden')}</dd>
		{:else if service.command}
			<dt>{t('compose.command')}</dt>
			<dd class="mono break">{formatArgv(service.command)}</dd>
		{/if}
		{#if service.volumes.length}
			<dt>{t('compose.volumes')}</dt>
			<dd class="mono break">
				{#each service.volumes as volume (volume.target)}
					<div>
						{volume.source} → {volume.target}{#if volume.read_only}{' '}<span class="muted">({t('compose.readOnly')})</span>{/if}
					</div>
				{/each}
			</dd>
		{/if}
		{#if service.depends_on.length}
			<dt>{t('compose.after')}</dt>
			<dd class="mono break">{service.depends_on.join(', ')}</dd>
		{/if}
	</dl>

	<div class="grid">
		<div class="field">
			<TextField
				label={t('compose.domains')}
				placeholder="app.example.com"
				spellcheck="false"
				autocapitalize="off"
				hint={t('compose.domainsHint')}
				bind:value={fields.domains}
			/>
			{#if suggested && suggested !== fields.domains.trim()}
				<div>
					<Button size="sm" onclick={() => (fields.domains = suggested)}>{t('compose.useDomains', { domains: suggested })}</Button>
				</div>
			{/if}
		</div>
		<TextField
			label={t('compose.port')}
			inputmode="numeric"
			placeholder={service.port?.toString() ?? service.ports.join(', ')}
			hint={t('compose.portHint')}
			error={errors?.port}
			bind:value={fields.port}
		/>
		<TextField
			label={t('compose.probePort')}
			inputmode="numeric"
			placeholder={(service.probe_port ?? (service.domains.length ? service.port : null))?.toString() ?? '0'}
			hint={t('compose.probePortHint')}
			error={errors?.probePort}
			bind:value={fields.probePort}
		/>
	</div>

	{#if service.variables.length}
		<div>
			<h4>{t('compose.variables')}</h4>
			<p class="small muted">{t('compose.variablesHint')}</p>
			<ul>
				{#each service.variables as variable (variable.name)}
					<li>
						<span class="mono break name">{variable.name}</span>
						<span class="small break value">
							{#if variable.value !== null && !variable.empty}
								<span class="mono">{variable.value}</span>
							{:else}
								<span class="muted">
									{variable.empty ? t('compose.valueEmpty') : t('compose.valueHidden')}{#if variable.detected}{' '}({tv(
											'compose.detected',
											variable.detected
										)}){/if}
								</span>
							{/if}
						</span>
						<label class="row small">
							<input
								type="checkbox"
								aria-label={t('compose.secretFor', { name: variable.name })}
								checked={fields.secrets[variable.name] ?? variable.secret}
								onchange={(e) => (fields.secrets[variable.name] = e.currentTarget.checked)}
							/>
							{t('compose.secret')}
						</label>
					</li>
				{/each}
			</ul>
		</div>
	{/if}
	{#if findings.length}<ComposeFindings {findings} />{/if}
</article>

<style>
	article {
		border: 1px solid var(--border);
		border-radius: var(--radius-sm);
		padding: 0.8rem;
		display: flex;
		flex-direction: column;
		gap: 0.75rem;
		min-width: 0;
	}
	h4 {
		margin: 0;
		font-size: 0.85rem;
	}
	p {
		margin: 0;
	}
	dl {
		display: grid;
		grid-template-columns: max-content minmax(0, 1fr);
		gap: 0.25rem 0.75rem;
		margin: 0;
	}
	dt {
		color: var(--text-muted);
	}
	dd {
		margin: 0;
	}
	.field {
		display: flex;
		flex-direction: column;
		gap: 0.4rem;
		min-width: 0;
	}
	ul {
		list-style: none;
		margin: 0.4rem 0 0;
		padding: 0;
	}
	li {
		display: grid;
		grid-template-columns: minmax(0, 2fr) minmax(0, 3fr) auto;
		align-items: baseline;
		gap: 0.25rem 0.75rem;
		padding: 0.3rem 0;
		border-top: 1px solid var(--border);
	}
	.name {
		font-size: 0.85rem;
	}
	@media (max-width: 560px) {
		dl {
			grid-template-columns: minmax(0, 1fr);
		}
		dd {
			margin-bottom: 0.3rem;
		}
		li {
			grid-template-columns: minmax(0, 1fr) auto;
		}
		.value {
			grid-column: 1 / -1;
			grid-row: 2;
		}
	}
</style>
