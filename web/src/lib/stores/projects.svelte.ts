// Display names of the projects, by slug, for every place that names a
// project or a service (`project/service`). Loaded once by the app layout and
// updated when a project is created or renamed; a project without a display
// name is shown by its slug.

import type { Project } from '../api/types.ts';

class ProjectNames {
	/** slug → display name (only projects that have one). */
	labels = $state<Record<string, string>>({});

	/** Replaces every known display name with those of `projects`. */
	setAll(projects: readonly Project[]): void {
		const labels: Record<string, string> = {};
		for (const p of projects) if (p.display_name) labels[p.name] = p.display_name;
		this.labels = labels;
	}

	/** Records the display name of one project (after a create or a rename). */
	remember(project: Project): void {
		const { [project.name]: _previous, ...rest } = this.labels;
		this.labels = project.display_name ? { ...rest, [project.name]: project.display_name } : rest;
	}

	/** Loads the display names, keeping the known ones if the request fails. */
	async load(list: () => Promise<Project[]>): Promise<void> {
		try {
			this.setAll(await list());
		} catch {
			// Not fatal: projects are shown by their slug.
		}
	}

	/** The display name of `slug`, if it has one. */
	displayName(slug: string): string | undefined {
		return this.labels[slug];
	}

	/** The label of `slug`: its display name, or the slug itself. */
	label(slug: string): string {
		return this.labels[slug] ?? slug;
	}
}

export const projectNames = new ProjectNames();
