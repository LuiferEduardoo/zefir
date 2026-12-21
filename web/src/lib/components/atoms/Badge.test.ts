import { createRawSnippet } from 'svelte';
import { render } from 'svelte/server';
import { describe, expect, it } from 'vitest';
import Badge from './Badge.svelte';

const text = (value: string) => createRawSnippet(() => ({ render: () => `<span>${value}</span>` }));

describe('Badge', () => {
	it('renders its tone and content', () => {
		const { body } = render(Badge, { props: { tone: 'danger', children: text('failed') } });
		expect(body).toContain('badge danger');
		expect(body).toContain('failed');
	});
});
