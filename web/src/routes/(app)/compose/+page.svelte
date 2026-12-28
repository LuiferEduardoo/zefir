<script lang="ts">
	import type { ComposeBody, ComposeImported, ComposePreview } from '#lib/api/types.ts';
	import PageHeader from '#lib/components/molecules/PageHeader.svelte';
	import Section from '#lib/components/molecules/Section.svelte';
	import ComposeForm from '#lib/components/organisms/ComposeForm.svelte';
	import ComposePlan from '#lib/components/organisms/ComposePlan.svelte';
	import InstantiationResult from '#lib/components/organisms/InstantiationResult.svelte';
	import { instantiationProgress } from '#lib/catalog.ts';
	import {
		addServices,
		composeBody,
		emptyComposeFields,
		isPreviewed,
		unknownChoices,
		withoutChoices,
		type ComposeErrors,
		type ComposeFields
	} from '#lib/compose.ts';
	import { t } from '#lib/i18n/i18n.svelte.ts';
	import { activeNodes } from '#lib/nodes.ts';
	import { Action } from '#lib/stores/action.svelte.ts';
	import { projectNames } from '#lib/stores/projects.svelte.ts';
	import { api } from '#lib/stores/session.svelte.ts';
	import { followStack, type LatestDeployments } from '#lib/stores/stack-progress.ts';
	import { toasts } from '#lib/stores/toasts.svelte.ts';
	import { onMount } from 'svelte';

	// The file and its values live only here, never in storage.
	let fields = $state<ComposeFields>(emptyComposeFields());
	let errors = $state<ComposeErrors>({});
	let nodes = $state<string[]>([]);
	let preview = $state<ComposePreview | null>(null);
	/** What `preview` answers; `null` if it cannot be trusted any more. */
	let previewed = $state<ComposeBody | null>(null);
	const stale = $derived(!isPreviewed(fields, previewed));
	const previewing = new Action();
	const creating = new Action();

	let result = $state<ComposeImported | null>(null);
	let latest = $state<LatestDeployments>({});
	const progress = $derived(result ? instantiationProgress(result.deploy_order, latest) : []);

	onMount(() => {
		void api.nodes
			.list()
			.then((fleet) => (nodes = activeNodes(fleet).map((n) => n.name)))
			.catch(() => {});
	});

	async function update() {
		const built = composeBody(fields);
		errors = built.errors;
		if (!built.body) return;
		const body = built.body;
		creating.reset();
		const answer = await previewing.run(() => api.compose.preview(body));
		if (!answer) return;
		addServices(fields, answer);
		preview = answer;
		previewed = body;
	}

	async function forget() {
		if (!preview) return;
		fields = withoutChoices(fields, unknownChoices(preview));
		await update();
	}

	async function create() {
		if (!preview?.digest || !previewed || stale) return;
		const body: ComposeBody = { ...previewed, digest: preview.digest };
		const created = await creating.run(() => api.compose.import(body));
		if (!created) {
			// Whatever went wrong, what was previewed may not hold any more.
			previewed = null;
			return;
		}
		projectNames.remember(created.project);
		latest = {};
		result = created;
		fields = emptyComposeFields();
		preview = null;
		previewed = null;
		toasts.push(t('catalog.created', { name: created.project.name }));
	}

	$effect(() => {
		if (!result) return;
		return followStack(result.project.name, result.deploy_order, (next) => (latest = next));
	});
</script>

<PageHeader
	title={t('compose.title')}
	subtitle={t('compose.subtitle')}
	breadcrumbs={[{ href: '/projects', label: t('nav.projects') }]}
/>

{#if result}
	<Section title={result.project.name}>
		<InstantiationResult result={{ ...result, secrets: [] }} {progress} showSecrets={false} onHideSecrets={() => {}} />
	</Section>
{:else}
	<Section title={t('compose.sourceTitle')}>
		<ComposeForm bind:fields {errors} {nodes} {preview} busy={previewing.busy} error={previewing.error} onPreview={update} />
	</Section>
	{#if preview}
		<Section title={t('compose.preview')}>
			<ComposePlan
				{preview}
				bind:fields
				{errors}
				{stale}
				previewing={previewing.busy}
				busy={creating.busy}
				error={creating.error}
				onPreview={update}
				onForget={forget}
				onCreate={create}
			/>
		</Section>
	{/if}
{/if}
