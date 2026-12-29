import { render } from 'svelte/server';
import { describe, expect, it } from 'vitest';
import type { Scope, User } from '../../api/types.ts';
import UserTable from './UserTable.svelte';

const user = (id: string, role: Scope): User => ({ id, username: `name-${id}`, role, created_at: 0 });

describe('UserTable', () => {
	it('offers a role and deletion for others, not for oneself', () => {
		const { body } = render(UserTable, {
			props: {
				users: [user('1', 'admin'), user('2', 'read')],
				me: '1',
				onRole: async () => true,
				onDelete: () => {}
			}
		});
		expect(body.match(/<select/g)?.length).toBe(1);
		expect(body).toContain('aria-label="Role of name-2"');
		expect(body).toMatch(/<option value="read" selected[^>]*>Viewer/);
		expect(body.match(/>\s*Delete\s*</g)?.length).toBe(1);
	});
});
