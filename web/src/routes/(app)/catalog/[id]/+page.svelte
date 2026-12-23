<script lang="ts">
	import { page } from '$app/state';
	import type { Deployment, Instantiation, Template } from '#lib/api/types.ts';
	import AsyncState from '#lib/components/molecules/AsyncState.svelte';
	import PageHeader from '#lib/components/molecules/PageHeader.svelte';
	import Section from '#lib/components/molecules/Section.svelte';
	import CatalogForm from '#lib/components/organisms/CatalogForm.svelte';
	import InstantiationResult from '#lib/components/organisms/InstantiationResult.svelte';
	import TemplateDetails from '#lib/components/organisms/TemplateDetails.svelte';
	import { emptyCatalogFields, instantiateBody, type CatalogErrors, type CatalogFields } from '#lib/catalog-form.ts';
	import { instantiationProgress, progressFinished } from '#lib/catalog.ts';
	import { t } from '#lib/i18n/i18n.svelte.ts';
	import { activeNodes } from '#lib/nodes.ts';
	import { poll } from '#lib/poll.ts';
	import { Action } from '#lib/stores/action.svelte.ts';
	import { projectNames } from '#lib/stores/projects.svelte.ts';
	import { api } from '#lib/stores/session.svelte.ts';
	import { toasts } from '#lib/stores/toasts.svelte.ts';

	const id = $derived(page.params.id ?? '');

	let template = $state<Template | null>(null);
	let nodes = $state<string[]>([]);
	let loading = $state(true);
	let loadError = $state<unknown>(null);

	let fields = $state<CatalogFields>({ project: '', displayName: '', domain: '', node: '', inputs: {} });
	let errors = $state<CatalogErrors>({});
	const submit = new Action();

	/** The answer of the instantiation: its secrets live only here, never in storage. */
	let result = $state<Instantiation | null>(null);
	let showSecrets = $state(true);
	/** The latest deployment of each new service (`null`: none yet). */
	let latest = $state<Record<string, Deployment | null>>({});
	const progress = $derived(result ? instantiationProgress(result.deploy_order, latest) : []);

	async function load(templateId: string) {
		loading = true;
		result = null;
		latest = {};
		errors = {};
		submit.reset();
		try {
			const [loaded, fleet] = await Promise.all([
				api.templates.get(templateId),
				api.nodes.list().catch(() => [])
			]);
			template = loaded;
			nodes = activeNodes(fleet).map((n) => n.name);
			fields = emptyCatalogFields(loaded);
			loadError = null;
		} catch (e) {
			loadError = e;
		} finally {
			loading = false;
		}
	}

	$effect(() => {
		void load(id);
	});

	async function instantiate() {
		if (!template) return;
		const built = instantiateBody(template, fields);
		errors = built.errors;
		if (!built.body) return;
		const body = built.body;
		const templateId = template.id;
		const created = await submit.run(() => api.templates.instantiate(templateId, body));
		if (!created) return;
		projectNames.remember(created.project);
		showSecrets = true;
		latest = {};
		result = created;
		toasts.push(t('catalog.created', { name: created.project.name }));
	}

	// Follow the deployments of the new services until every one succeeded or the chain stopped.
	$effect(() => {
		if (!result) return;
		const project = result.project.name;
		const order = result.deploy_order;
		const services = order.flat();
		const refresh = async (): Promise<boolean> => {
			const lists = await Promise.all(
				services.map((s) => api.deployments.listForService(project, s, 1).catch(() => undefined))
			);
			const next = { ...latest };
			services.forEach((s, i) => {
				const list = lists[i];
				if (list) next[s] = list[0] ?? null;
			});
			latest = next;
			return !progressFinished(instantiationProgress(order, next));
		};
		void refresh().catch(() => {});
		return poll(refresh, 2000);
	});
</script>

<PageHeader title={template?.name ?? id} breadcrumbs={[{ href: '/catalog', label: t('nav.catalog') }]} />

<AsyncState {loading} error={loadError}>
	{#if template}
		{#if result}
			<Section title={template.name}>
				<InstantiationResult {result} {progress} {showSecrets} onHideSecrets={() => (showSecrets = false)} />
			</Section>
		{:else}
			<section class="card">
				<TemplateDetails {template} />
			</section>
			<Section title={t('catalog.formTitle')}>
				<CatalogForm
					{template}
					bind:fields
					{errors}
					{nodes}
					busy={submit.busy}
					error={submit.error}
					onSubmit={instantiate}
				/>
			</Section>
		{/if}
	{/if}
</AsyncState>
