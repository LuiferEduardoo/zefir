import { render } from 'svelte/server';
import { describe, expect, it } from 'vitest';
import type { EnrollToken } from '../../api/types.ts';
import EnrollTokenList from './EnrollTokenList.svelte';

const token = (overrides: Partial<EnrollToken>): EnrollToken => ({
	id: 'tok-123456789',
	node_name: null,
	tags: [],
	created_by: null,
	created_at: 0,
	expires_at: 100,
	used_at: null,
	node_id: null,
	...overrides
});

describe('EnrollTokenList', () => {
	it('tells unused, used and expired tokens apart, and only offers to delete unused ones', () => {
		const { body } = render(EnrollTokenList, {
			props: {
				tokens: [
					token({ id: 'a', node_name: 'edge-1', tags: ['prod'] }),
					token({ id: 'b', used_at: 10, node_id: 'n1' }),
					token({ id: 'c', expires_at: 10 })
				],
				now: 50,
				onDelete: () => {}
			}
		});
		expect(body).toContain('edge-1');
		expect(body).toContain('chosen by the agent');
		expect(body).toContain('unused');
		expect(body).toContain('used');
		expect(body).toContain('expired');
		expect(body.match(/>Delete</g)?.length).toBe(2);
	});
});
