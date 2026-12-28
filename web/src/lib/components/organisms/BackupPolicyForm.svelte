<script lang="ts">
	import type { BackupDestination, BackupPolicyBody } from '../../api/types.ts';
	import {
		BACKUP_ENGINES,
		LOCAL,
		localRun,
		policyBody,
		WEEKDAYS,
		weekdayName,
		type PolicyDraft
	} from '../../backups.ts';
	import { t, tv } from '../../i18n/i18n.svelte.ts';
	import Button from '../atoms/Button.svelte';
	import Field from '../molecules/Field.svelte';
	import Notice from '../molecules/Notice.svelte';
	import TextField from '../molecules/TextField.svelte';

	interface Props {
		draft: PolicyDraft;
		destinations: readonly BackupDestination[];
		/** Names of the service's secrets, suggested for the password. */
		secretKeys: readonly string[];
		/** The values were guessed from the service. */
		suggested?: boolean;
		busy: boolean;
		error: string | null;
		onSubmit: (body: BackupPolicyBody) => void;
		onCancel: () => void;
	}

	let {
		draft = $bindable(),
		destinations,
		secretKeys,
		suggested = false,
		busy,
		error,
		onSubmit,
		onCancel
	}: Props = $props();

	const uid = $props.id();
	let errors = $state<Record<string, string>>({});

	const mongo = $derived(draft.engine === 'mongodb');
	const mysql = $derived(draft.engine === 'mysql' || draft.engine === 'mariadb');
	const clock = $derived(localRun(draft.schedule));

	function submit(event: SubmitEvent) {
		event.preventDefault();
		const result = policyBody(draft);
		errors = result.errors;
		if (result.body) onSubmit(result.body);
	}
</script>

<form class="stack" onsubmit={submit} novalidate autocomplete="off">
	{#if suggested && draft.engine}<p class="small muted">{t('backups.suggested')}</p>{/if}
	<div class="grid">
		<Field label={t('backups.engineLabel')} for="engine-{uid}" error={errors.engine}>
			<select id="engine-{uid}" bind:value={draft.engine}>
				<option value="" disabled>{t('backups.engineChoose')}</option>
				{#each BACKUP_ENGINES as engine (engine)}<option value={engine}>{tv('backups.engine', engine)}</option>{/each}
			</select>
		</Field>
		{#if !(mongo && draft.allDatabases)}
			<TextField label={t('backups.colDatabase')} class="mono" spellcheck="false" error={errors.database} bind:value={draft.database} />
		{/if}
		<TextField
			label={t('backups.username')}
			class="mono"
			spellcheck="false"
			hint={mysql ? t('backups.rootHint') : undefined}
			error={errors.username}
			bind:value={draft.username}
		/>
		<TextField
			label={t('backups.passwordKey')}
			class="mono"
			spellcheck="false"
			list="secrets-{uid}"
			hint={t('backups.passwordKeyHint')}
			error={errors.passwordKey}
			bind:value={draft.passwordKey}
		/>
		<datalist id="secrets-{uid}">
			{#each secretKeys as key (key)}<option value={key}></option>{/each}
		</datalist>
	</div>
	{#if mongo}
		<label class="row small"><input type="checkbox" bind:checked={draft.allDatabases} /> {t('backups.allDatabases')}</label>
	{/if}
	<div class="grid">
		<Field label={t('backups.destination')} for="destination-{uid}">
			<select id="destination-{uid}" bind:value={draft.destination}>
				<option value={LOCAL}>{t('backups.localDisk')}</option>
				{#each destinations as destination (destination.id)}<option value={destination.id}>{destination.name}</option>{/each}
			</select>
		</Field>
		<Field label={t('backups.every')} for="every-{uid}">
			<select id="every-{uid}" bind:value={draft.schedule.every}>
				<option value="daily">{t('backups.everyDaily')}</option>
				<option value="weekly">{t('backups.everyWeekly')}</option>
				<option value="manual">{t('backups.everyManual')}</option>
			</select>
		</Field>
		{#if draft.schedule.every === 'weekly'}
			<Field label={t('backups.day')} for="day-{uid}">
				<select id="day-{uid}" bind:value={draft.schedule.day}>
					{#each WEEKDAYS as day (day)}<option value={day}>{weekdayName(day)}</option>{/each}
				</select>
			</Field>
		{/if}
		{#if draft.schedule.every !== 'manual'}
			<TextField
				label={t('backups.time')}
				class="mono"
				placeholder="03:00"
				hint={clock ? t('backups.localTime', { time: clock }) : undefined}
				error={errors.time}
				bind:value={draft.schedule.time}
			/>
			<TextField
				label={t('backups.keep')}
				inputmode="numeric"
				hint={t('backups.keepHint')}
				error={errors.keep}
				bind:value={draft.keep}
			/>
		{/if}
	</div>
	{#if draft.destination === LOCAL}
		<Notice tone="warning">{t('backups.localWarning')}</Notice>
	{/if}
	{#if error}<Notice tone="danger">{error}</Notice>{/if}
	<div class="row">
		<Button type="submit" variant="primary" {busy}>{t('common.save')}</Button>
		<Button variant="ghost" onclick={onCancel}>{t('common.cancel')}</Button>
	</div>
</form>
