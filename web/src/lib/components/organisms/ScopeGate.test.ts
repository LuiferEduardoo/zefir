import { createRawSnippet } from 'svelte';
import { render } from 'svelte/server';
import { describe, expect, it } from 'vitest';
import type { Scope } from '../../api/types.ts';
import ScopeGate from './ScopeGate.svelte';

const children = createRawSnippet(() => ({ render: () => '<p>the page</p>' }));
const gate = (pathname: string, held: Scope[]) =>
	render(ScopeGate, { props: { pathname, can: (scope: Scope) => held.includes(scope), children } }).body;

describe('ScopeGate', () => {
	it('explains that an administrator is needed instead of mounting the page', () => {
		const body = gate('/settings/users', ['read', 'deploy']);
		expect(body).toContain('Only an administrator can open this page.');
		expect(body).not.toContain('the page</p>');
	});

	it('shows the page to who may open it', () => {
		expect(gate('/settings/users', ['read', 'deploy', 'admin'])).toContain('the page</p>');
		expect(gate('/settings', ['read'])).toContain('the page</p>');
	});
});
