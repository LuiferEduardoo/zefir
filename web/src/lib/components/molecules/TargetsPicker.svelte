<script lang="ts">
	import Field from './Field.svelte';

	interface Props {
		/** The nodes the service is placed on. */
		nodes: readonly string[];
		/** Chosen node names (none: every placed node). */
		selected: string[];
		/** Tags typed as text (every placed node with all of them). */
		tags: string;
		error?: string | null;
	}

	let { nodes, selected = $bindable(), tags = $bindable(), error }: Props = $props();

	const uid = $props.id();
	const narrowed = $derived(selected.length > 0 || tags.trim() !== '');

	function toggle(node: string, checked: boolean) {
		selected = checked ? [...selected, node] : selected.filter((n) => n !== node);
	}
</script>

<details class="targets" open={narrowed || !!error}>
	<summary class="small">
		Targets: {narrowed ? 'narrowed' : 'every node of the service'}
	</summary>
	<div class="stack body">
		<p class="small muted">Deploy and roll back only on some of the service's nodes. Never adds a node.</p>
		{#if nodes.length}
			<fieldset>
				<legend class="small">Nodes</legend>
				{#each nodes as node (node)}
					<label class="check small">
						<input
							type="checkbox"
							checked={selected.includes(node)}
							onchange={(e) => toggle(node, e.currentTarget.checked)}
						/>
						{node}
					</label>
				{/each}
			</fieldset>
		{/if}
		<Field label="With all tags" for="targets-tags-{uid}" hint="Separated by commas or spaces." {error}>
			<input id="targets-tags-{uid}" spellcheck="false" placeholder="prod" bind:value={tags} />
		</Field>
	</div>
</details>

<style>
	.targets summary {
		cursor: pointer;
		color: var(--text-muted);
	}
	.body {
		gap: 0.5rem;
		margin-top: 0.5rem;
	}
	fieldset {
		border: none;
		margin: 0;
		padding: 0;
		display: flex;
		flex-wrap: wrap;
		gap: 0.25rem 1rem;
	}
	legend {
		font-weight: 600;
		padding: 0;
		margin-bottom: 0.25rem;
	}
	.check {
		display: inline-flex;
		align-items: center;
		gap: 0.35rem;
	}
</style>
