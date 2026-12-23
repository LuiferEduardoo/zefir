// The form that instantiates a catalog template: its initial state,
// validation and the `POST /templates/{id}/instantiate` body. The server
// stays authoritative (docs/api.md#service-catalog); these checks only give
// earlier feedback.

import type { InstantiateBody, Template, TemplateInput } from './api/types.ts';
import { t } from './i18n/i18n.svelte.ts';
import { validateDisplayName, validateSlug } from './validation.ts';

export interface CatalogFields {
	/** The new project's slug. */
	project: string;
	displayName: string;
	/** Required when the template `needs_domain`, ignored otherwise. */
	domain: string;
	/** A node name, or `''` for the default node. */
	node: string;
	/** One value per template input, by key. */
	inputs: Record<string, string>;
}

export type CatalogErrors = Partial<Record<'project' | 'displayName' | 'domain' | 'node', string>> & {
	inputs?: Record<string, string>;
};

/** Whether the user must type a value: required inputs without a default. */
export const inputRequired = (input: TemplateInput): boolean => input.required && !input.default;

/** The form for `template`: display name set to its name, inputs to their defaults. */
export function emptyCatalogFields(template: Template): CatalogFields {
	return {
		project: '',
		displayName: template.name,
		domain: '',
		node: '',
		inputs: Object.fromEntries(template.inputs.map((input) => [input.key, input.default ?? '']))
	};
}

const EMAIL = /^[^\s@]+@[^\s@]+\.[^\s@]+$/;
/** A host name: dot-separated labels of letters, digits and inner dashes. */
const DOMAIN = /^(?=.{1,253}$)([a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$/;

/** A domain as the server stores it: trimmed and lowercase. */
export const normalizeDomain = (value: string): string => value.trim().toLowerCase();

/** Validates the form and builds the instantiation body (`null` while there are errors). */
export function instantiateBody(
	template: Template,
	fields: CatalogFields
): { body: InstantiateBody | null; errors: CatalogErrors } {
	const errors: CatalogErrors = {};
	const project = fields.project.trim();
	const projectError = validateSlug(project);
	if (projectError) errors.project = projectError;

	const displayNameError = validateDisplayName(fields.displayName);
	if (displayNameError) errors.displayName = displayNameError;

	const domain = normalizeDomain(fields.domain);
	if (template.needs_domain) {
		if (!domain) errors.domain = t('catalog.domainRequired');
		else if (!DOMAIN.test(domain)) errors.domain = t('catalog.domainInvalid');
	}

	const node = fields.node.trim();
	if (node) {
		const nodeError = validateSlug(node);
		if (nodeError) errors.node = nodeError;
	}

	const inputs: Record<string, string> = {};
	const inputErrors: Record<string, string> = {};
	for (const input of template.inputs) {
		const value = (fields.inputs[input.key] ?? '').trim();
		if (!value) {
			if (inputRequired(input)) inputErrors[input.key] = t('catalog.inputRequired');
			continue;
		}
		if (input.kind === 'email' && !EMAIL.test(value)) {
			inputErrors[input.key] = t('catalog.emailInvalid');
			continue;
		}
		inputs[input.key] = value;
	}
	if (Object.keys(inputErrors).length) errors.inputs = inputErrors;

	if (Object.keys(errors).length) return { body: null, errors };

	const body: InstantiateBody = { project };
	const displayName = fields.displayName.trim();
	if (displayName) body.display_name = displayName;
	if (template.needs_domain) body.domain = domain;
	if (node) body.node = node;
	if (Object.keys(inputs).length) body.inputs = inputs;
	return { body, errors };
}
