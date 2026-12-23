import { render } from 'svelte/server';
import { describe, expect, it } from 'vitest';
import DisplayNameForm from './DisplayNameForm.svelte';

const props = (value: string | null) => ({
	name: 'shop',
	value,
	busy: false,
	error: null,
	onSave: () => {},
	onCancel: () => {}
});

describe('DisplayNameForm', () => {
	it('starts from the current display name and explains the slug stays', () => {
		const { body } = render(DisplayNameForm, { props: props('Online Shop') });
		expect(body).toContain('value="Online Shop"');
		expect(body).toContain('Leave empty to show shop');
		expect(body).toContain('placeholder="shop"');
	});

	it('starts empty without a display name', () => {
		const { body } = render(DisplayNameForm, { props: props(null) });
		expect(body).toContain('value=""');
	});
});
