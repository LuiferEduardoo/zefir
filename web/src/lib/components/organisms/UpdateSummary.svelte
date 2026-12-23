<script lang="ts">
	import type { UpdateStatus } from '../../api/types.ts';
	import { t, tv } from '../../i18n/i18n.svelte.ts';
	import { canApply, phaseTone } from '../../updates.ts';
	import Badge from '../atoms/Badge.svelte';
	import Button from '../atoms/Button.svelte';
	import Time from '../atoms/Time.svelte';
	import ConfirmButton from '../molecules/ConfirmButton.svelte';
	import Notice from '../molecules/Notice.svelte';

	interface Props {
		status: UpdateStatus;
		/** Whether the user may check and apply (the `admin` scope). */
		admin: boolean;
		checking?: boolean;
		applying?: boolean;
		onCheck: () => void;
		onApply: () => void;
	}

	let { status, admin, checking = false, applying = false, onCheck, onApply }: Props = $props();

	const latest = $derived(status.latest);
	const tone = $derived(
		status.status === 'available' ? 'info' : status.status === 'up_to_date' ? 'success' : 'warning'
	);
	const question = $derived(
		status.available
			? t('updates.applyQuestion', { from: status.current_version, to: latest?.version ?? '' })
			: t('updates.applyAgentsQuestion', { version: status.current_version })
	);
</script>

<div class="stack">
	<dl class="facts">
		<div>
			<dt>{t('updates.current')}</dt>
			<dd class="mono">{status.current_version}</dd>
		</div>
		<div>
			<dt>{t('updates.latest')}</dt>
			<dd>
				{#if latest}<span class="mono">{latest.version}</span>{:else}{t('updates.none')}{/if}
				<Badge {tone}>{tv('updates.status', status.status)}</Badge>
			</dd>
		</div>
		<div>
			<dt>{t('updates.checked')}</dt>
			<dd>{#if status.checked_at}<Time at={status.checked_at} />{:else}{t('updates.never')}{/if}</dd>
		</div>
		{#if status.next_window_at}
			<div>
				<dt>{t('updates.nextWindow')}</dt>
				<dd><Time at={status.next_window_at} absolute /></dd>
			</div>
		{/if}
		{#if status.last_run}
			<div>
				<dt>{t('updates.lastRun')}</dt>
				<dd>
					<span class="mono"
						>{t('updates.lastRunLine', { from: status.last_run.from, to: status.last_run.to ?? '?' })}</span
					>
					<Badge tone={phaseTone(status.last_run.phase)}>{tv('updates.phase', status.last_run.phase)}</Badge>
					{#if status.last_run.error}<span class="small muted">{status.last_run.error}</span>{/if}
				</dd>
			</div>
		{/if}
	</dl>

	{#if !status.check_enabled}<Notice>{t('updates.checkDisabled')}</Notice>{/if}
	{#if status.check_error}<Notice tone="warning">{t('updates.checkError', { error: status.check_error })}</Notice>{/if}
	{#if status.status === 'major_upgrade'}<Notice tone="warning">{t('updates.majorHelp')}</Notice>{/if}
	{#if status.status === 'not_installable'}<Notice tone="warning">{t('updates.notInstallableHelp')}</Notice>{/if}
	{#if status.available && !status.updater_installed}<Notice tone="warning">{t('updates.updaterMissing')}</Notice>{/if}
	{#if status.request}<Notice>{t('updates.pending', { version: status.request.version })}</Notice>{/if}
	{#if status.skipped_version}<Notice tone="warning">{t('updates.skipped', { version: status.skipped_version })}</Notice>{/if}

	{#if admin}
		<div class="actions">
			{#if status.check_enabled}
				<Button busy={checking} onclick={onCheck}>{t('updates.checkNow')}</Button>
			{/if}
			{#if canApply(status)}
				<ConfirmButton variant="primary" busy={applying} {question} onConfirm={onApply}>
					{status.available ? t('updates.apply') : t('updates.applyAgents')}
				</ConfirmButton>
			{/if}
		</div>
	{/if}

	{#if latest && latest.version !== status.current_version}
		<section class="notes">
			<h3>{t('updates.releaseNotes')} · <span class="mono">{latest.name}</span></h3>
			<p class="small muted">{t('updates.published', { date: latest.published_at })}</p>
			<!-- Markdown source, shown as text: never rendered as HTML. -->
			<pre>{latest.notes}</pre>
			{#if latest.url.startsWith('https://')}
				<a href={latest.url} target="_blank" rel="noopener noreferrer">{t('updates.openRelease')}</a>
			{/if}
		</section>
	{/if}
</div>

<style>
	.facts {
		display: grid;
		grid-template-columns: repeat(auto-fit, minmax(12rem, 1fr));
		gap: 0.75rem;
		margin: 0;
	}
	dt {
		font-size: 0.8rem;
		color: var(--text-muted);
	}
	dd {
		margin: 0.15rem 0 0;
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 0.4rem;
	}
	.actions {
		display: flex;
		flex-wrap: wrap;
		gap: 0.5rem;
	}
	pre {
		white-space: pre-wrap;
		overflow-wrap: anywhere;
		max-height: 24rem;
		overflow: auto;
		padding: 0.75rem;
		border-radius: var(--radius-sm);
		background: var(--surface-2, var(--bg));
		border: 1px solid var(--border);
		font-size: 0.85rem;
	}
	h3 {
		margin: 0;
		font-size: 1rem;
	}
</style>
