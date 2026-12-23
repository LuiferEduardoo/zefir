<script lang="ts">
	import type { GithubApp } from '../../api/types.ts';
	import { t, tv } from '../../i18n/i18n.svelte.ts';
	import Badge from '../atoms/Badge.svelte';
	import Button from '../atoms/Button.svelte';
	import Time from '../atoms/Time.svelte';
	import ConfirmButton from '../molecules/ConfirmButton.svelte';

	interface Props {
		apps: readonly GithubApp[];
		busy?: boolean;
		/** Opens GitHub's installation page of the App. */
		onInstall: (app: GithubApp) => void;
		onSync: (app: GithubApp) => void;
		onRemove: (app: GithubApp) => void;
	}

	let { apps, busy = false, onInstall, onSync, onRemove }: Props = $props();
</script>

{#if apps.length === 0}
	<p class="muted small">{t('git.noApps')}</p>
{:else}
	<ul class="apps">
		{#each apps as app (app.id)}
			<li class="stack app">
				<div class="head">
					<div>
						<a href={app.html_url} target="_blank" rel="noopener noreferrer"><strong>{app.name}</strong></a>
						<div class="small muted">{t('git.appOwner', { owner: app.owner })}</div>
					</div>
					<div class="row">
						<Button size="sm" variant={app.installations.length ? 'secondary' : 'primary'} {busy} onclick={() => onInstall(app)}>
							{app.installations.length ? t('git.configure') : t('git.install')}
						</Button>
						<Button size="sm" {busy} onclick={() => onSync(app)}>{t('git.sync')}</Button>
						<ConfirmButton
							size="sm"
							{busy}
							question={t('git.removeQuestion', { name: app.name })}
							confirmLabel={t('common.remove')}
							onConfirm={() => onRemove(app)}>{t('common.remove')}</ConfirmButton
						>
					</div>
				</div>
				{#if app.installations.length === 0}
					<p class="muted small">{t('git.noInstallations')}</p>
				{:else}
					<div class="table-wrap">
						<table>
							<thead>
								<tr>
									<th>{t('git.colAccount')}</th>
									<th>{t('git.colType')}</th>
									<th>{t('git.colRepositories')}</th>
									<th>{t('shell.colUpdated')}</th>
								</tr>
							</thead>
							<tbody>
								{#each app.installations as installation (installation.id)}
									<tr>
										<td class="break">
											{installation.account}
											{#if installation.suspended}<Badge tone="warning">{t('git.suspended')}</Badge>{/if}
										</td>
										<td class="small">{tv('git.accountType', installation.account_type)}</td>
										<td class="small">{tv('git.selection', installation.repository_selection)}</td>
										<td class="small"><Time at={installation.updated_at} /></td>
									</tr>
								{/each}
							</tbody>
						</table>
					</div>
				{/if}
			</li>
		{/each}
	</ul>
{/if}

<style>
	.apps {
		list-style: none;
		margin: 0;
		padding: 0;
		display: flex;
		flex-direction: column;
		gap: 0.75rem;
	}
	.app {
		border: 1px solid var(--border);
		border-radius: var(--radius);
		padding: 0.75rem;
		gap: 0.6rem;
	}
	.head {
		display: flex;
		flex-wrap: wrap;
		justify-content: space-between;
		align-items: flex-start;
		gap: 0.5rem;
	}
</style>
