<script lang="ts">
	// A link to a service named `project/service`, with the project's display
	// name (from the project names store) and its slug muted.
	import { servicePath } from '../../api/endpoints.ts';
	import { projectNames } from '../../stores/projects.svelte.ts';
	import ProjectName from '../atoms/ProjectName.svelte';

	interface Props {
		project: string;
		name: string;
	}

	let { project, name }: Props = $props();
</script>

<a href={servicePath(project, name)}
	><ProjectName name={project} displayName={projectNames.displayName(project)} suffix="/{name}" /></a
>
