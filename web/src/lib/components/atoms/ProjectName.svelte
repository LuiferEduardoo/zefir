<script lang="ts">
	// A project's label: its display name with the slug muted next to it, or
	// just the slug when it has no display name.
	interface Props {
		name: string;
		displayName?: string | null;
		/** Appended to the label (for example `/api` for a service). */
		suffix?: string;
	}

	let { name, displayName, suffix = '' }: Props = $props();
</script>

{#if displayName}<span>{displayName}{suffix}</span>
	<span class="slug muted small mono">{name}{suffix}</span>{:else}<span>{name}{suffix}</span>{/if}

<style>
	.slug {
		margin-left: 0.25rem;
		font-weight: normal;
	}
</style>
