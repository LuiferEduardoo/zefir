<script lang="ts">
	import type { RegistryCredential } from '../../api/types.ts';
	import Time from '../atoms/Time.svelte';
	import ConfirmButton from '../molecules/ConfirmButton.svelte';

	interface Props {
		credentials: readonly RegistryCredential[];
		busy?: boolean;
		onRemove: (credential: RegistryCredential) => void;
	}

	let { credentials, busy = false, onRemove }: Props = $props();
</script>

{#if credentials.length === 0}
	<p class="muted small">No registry credentials. Public images need none.</p>
{:else}
	<div class="table-wrap">
		<table>
			<thead>
				<tr><th>Registry</th><th>Username</th><th>Updated</th><th><span class="sr-only">Actions</span></th></tr>
			</thead>
			<tbody>
				{#each credentials as credential (credential.host)}
					<tr>
						<td class="mono break">{credential.host}</td>
						<td class="break">{credential.username}</td>
						<td class="small"><Time at={credential.updated_at} /></td>
						<td class="actions">
							<ConfirmButton
								size="sm"
								{busy}
								question="Remove the credential for {credential.host}?"
								confirmLabel="Remove"
								onConfirm={() => onRemove(credential)}>Remove</ConfirmButton
							>
						</td>
					</tr>
				{/each}
			</tbody>
		</table>
	</div>
{/if}

<style>
	.actions {
		text-align: right;
	}
</style>
